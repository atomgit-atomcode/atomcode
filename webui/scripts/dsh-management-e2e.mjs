// Exercise the shipped settings UI, authenticated loopback daemon and npm manager.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { access, cp, mkdir, mkdtemp, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { createServer as httpsServer } from 'node:https';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { gzipSync } from 'node:zlib';
import { chromium } from 'playwright';

const dist = resolve(process.env.DSH_P0_DIST);
const binary = resolve(process.env.DSH_DAEMON_BIN);
const dir = await mkdtemp(join(tmpdir(), 'atomcode-dsh-management-'));
let daemon, browser, index;
try {
  const home = join(dir, 'product');
  const runtime = join(home, 'dsh/runtime/0.2.2-rc.3', (await readFile(new URL('../../integrations/dsh/runtime-tar.sha256',import.meta.url),'utf8')).trim());
  await mkdir(runtime, { recursive: true });
  await cp(dist, runtime, { recursive: true });
  const portProbe = createServer();
  await new Promise((ok, fail) => portProbe.once('error', fail).listen(0, '127.0.0.1', ok));
  const port = portProbe.address().port;
  await new Promise(ok => portProbe.close(ok));
  const pkg = 'dsh-integrations-plugin';
  const cert = join(dir, 'index.crt');
  const key = join(dir, 'index.key');
  execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
    '-subj', '/CN=localhost', '-addext', 'subjectAltName=IP:127.0.0.1',
    '-keyout', key, '-out', cert], { stdio: 'ignore' });
  let reads = 0;
  const archive = process.env.DSH_RUNTIME_ARCHIVE && await readFile(process.env.DSH_RUNTIME_ARCHIVE);
  let servedArchive = gzipSync('wrong runtime'), downloads = 0;
  index = httpsServer({cert:await readFile(cert), key:await readFile(key)}, (req, res) => {
    if (archive && req.url.endsWith('/dsh-runtime.tar.gz')) {
      downloads++;
      res.end(servedArchive);
      return;
    }
    if (req.url !== '/index.json') { res.writeHead(404).end(); return; }
    reads++;
    res.setHeader('Content-Type', 'application/json');
    res.end(JSON.stringify({format:1, title:{en:'DSH fixture'}, plugins:[{
      name:pkg, versions:[{version:'0.3.1', publishTimestamp:1793145600,
        source:{type:'npm', registry:'https://registry.npmjs.org/'}}],
    }]}));
  });
  await new Promise((ok, fail) => index.once('error', fail).listen(0, '127.0.0.1', ok));
  const token = randomUUID();
  const headers = { Authorization: 'Bearer ' + token };
  daemon = spawn(binary, ['--host', '127.0.0.1', '--port', String(port), '--no-telemetry'], {
    cwd: dir, stdio: 'ignore', env: { ...process.env, NODE_EXTRA_CA_CERTS: cert, ATOMCODE_HOME: home, ATOMCODE_DAEMON_TOKEN: token, ATOMCODE_UPDATE_DOWNLOAD_BASE: `https://127.0.0.1:${index.address().port}` },
  });
  const base = 'http://127.0.0.1:' + port;
  for (let i = 0; i < 100; ++i) {
    if (daemon.exitCode !== null) throw new Error('Daemon exited during startup');
    if (await fetch(base + '/health', { headers }).then(r => r.ok, () => false)) break;
    await delay(100);
  }
  const inventory = async () => {
    const response = await fetch(base + '/plugins/dsh', { headers });
    assert.equal(response.status, 200);
    return response.json();
  };
  assert.deepEqual(await inventory(), []);
  browser = await chromium.launch({ executablePath: process.env.DSH_BROWSER || (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : chromium.executablePath()) });
  const page = await browser.newPage();
  // Keep the test daemon credential confined to its own origin.
  await page.route(base + '/**', route => route.continue({ headers: { ...route.request().headers(), ...headers } }));
  await page.addInitScript(() => {
    localStorage.setItem('atomcode.lang', 'en');
    localStorage.setItem('atomcode.onboarding.done', '1');
  });
  await page.goto(base);
  await page.locator('.sidebar-settings-btn:visible, .rail-btn-settings:visible').first().click();
  await page.getByRole('button', { name: 'DSH plugins', exact: true }).click();
  if (process.env.DSH_NESTED_FIXTURE_SPEC) {
    const spec = process.env.DSH_NESTED_FIXTURE_SPEC;
    const install = page.getByRole('button', {name:'Install', exact:true});
    await page.getByLabel('npm package or pinned Git URL').fill(spec);
    await install.click();
    const expected = 'dsh-nested-fixture@' + spec;
    const approval = page.getByLabel('Allow build script (enter the exact reported key)');
    await approval.waitFor({timeout:120000});
    assert.ok((await page.getByRole('alert').innerText()).includes('Pending build approvals: ' + expected));
    assert.deepEqual(await inventory(), []);
    await approval.fill(expected);
    await install.click();
    await page.getByRole('button', {name:'Trust this version', exact:true}).waitFor({timeout:120000});
    const [installed] = await inventory();
    assert.equal(installed.name, 'dsh-nested-fixture');
    assert.equal(installed.trusted, false);
    const output = join(home, 'dsh/profiles/atomcode/node_modules/dsh-nested-fixture/prepared.txt');
    assert.equal(await readFile(output, 'utf8'), 'prepared by approved Git build');
    await page.getByText('Manage', {exact:true}).click();
    await page.getByRole('button', {name:'Uninstall', exact:true}).click();
    await page.getByText('No DSH plugins selected.').waitFor();
    console.log('WebUI approved the nested Git build and kept plugin trust separate.');
  }
  await page.getByText('Choose from a DSH index', {exact:true}).click();
  await page.getByLabel('DSH index URL').fill('https://127.0.0.1:' + index.address().port + '/index.json');
  await page.getByRole('button', {name:'Read index', exact:true}).click();
  await page.getByRole('button', {name:pkg + '@0.3.1 · https://registry.npmjs.org/'}).click();
  assert.equal(reads, 1);
  assert.equal(await page.getByLabel('npm package or pinned Git URL').inputValue(), pkg + '@0.3.1');
  await page.getByRole('button', { name:'Install', exact:true }).click();
  const action = name => page.getByRole('button', {name, exact:true});
  await action('Trust this version').waitFor({ timeout: 120000 });
  assert.equal((await inventory())[0].trusted, false);
  await page.getByText('Verify the source before trusting. The plugin runs with the permissions of the user running AtomCode.').waitFor();
  await action('Trust this version').click();
  await page.getByText('Trusted', {exact:true}).waitFor();
  assert.equal((await inventory())[0].trusted, true);
  if (archive) {
    const previous = runtime + '-previous';
    await rename(runtime,previous);
    await action('Refresh').click();
    const restore = action('Install DSH runtime');
    await restore.waitFor();
    assert.equal((await inventory())[0].missing_runtime, true);
    assert.equal(downloads, 0);
    await restore.click();
    await page.getByRole('alert').filter({hasText:'pinned SHA-256'}).waitFor();
    assert.equal(downloads, 1);
    assert.equal((await inventory())[0].trusted, true);
    servedArchive = archive;
    await restore.click();
    await restore.waitFor({state:'detached'});
    const [row] = await inventory();
    assert.equal(row.trusted, true);
    assert.equal(row.missing_runtime, false);
    assert.equal(downloads, 2);
    await access(join(previous,'lib/main.mjs'));
    console.log('WebUI rejected a wrong runtime digest and restored the trusted package on retry.');
  }
  if (process.env.ATOMCODE_BIN) {
    const probe = spawn('python3', [new URL('../../integrations/dsh/verify-live-tui.py', import.meta.url).pathname, dir],
      {env:{...process.env, ATOMCODE_HOME:home, PYTHONDONTWRITEBYTECODE:'1'}, stdio:'inherit'});
    const stopped = new Promise(resolve => probe.once('exit', resolve));
    try {
      for (let i = 0; ; i++) {
        if (await access(join(dir, 'tui-ready')).then(() => true, () => false)) break;
        assert.ok(i < 400 && probe.exitCode === null, 'TUI failed to establish a session');
        await delay(100);
      }
      await page.getByLabel('npm package or pinned Git URL').fill('dsh-devkit-plugin@0.3.0');
      await action('Install').click();
      await action('Trust this version').waitFor({timeout:120000});
      assert.equal((await inventory()).find(row => row.name === pkg).trusted, true);
      await writeFile(join(dir,'web-install-complete'), '');
      assert.equal(await stopped, 0);
      const extra = page.locator('section').filter({has: page.getByText('dsh-devkit-plugin', {exact:true})}).last();
      await extra.getByText('Manage', {exact:true}).click();
      await extra.getByRole('button',{name:'Uninstall'}).click();
      await action('Trust this version').waitFor({state:'hidden'});
    } finally { if (probe.exitCode === null) probe.kill(); }
  }
  await page.getByText('Manage', {exact:true}).click();
  await action('Revoke trust').click();
  await action('Trust this version').waitFor();
  assert.equal((await inventory())[0].trusted, false);
  await action('Uninstall').click();
  await page.getByText('No DSH plugins selected.').waitFor();
  assert.deepEqual(await inventory(), []);
  console.log('Installed, trusted, revoked and removed the published DSH package through the WebUI and daemon.');
} finally {
  await browser?.close();
  if (index?.listening) await new Promise(ok => index.close(ok));
  if (daemon && daemon.exitCode === null && daemon.signalCode === null) {
    const exited = new Promise(ok => daemon.once('exit', ok));
    daemon.kill(); await exited;
  }
  await rm(dir, {recursive:true, force:true});
}
