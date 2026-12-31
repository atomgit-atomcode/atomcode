import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { daemonBinaries, globalCliPaths, matchedBinary } from '../../src/daemon/binary';
import { daemonIdentityMatches } from '../../src/daemon/identity';

async function main() {
  const win = globalCliPaths('win32', { PATH: ';"C:\\Program Files\\bin";.;relative', LOCALAPPDATA: 'C:\\Local' }, 'C:\\User');
  assert.deepEqual(win.slice(0, 2), ['C:\\Program Files\\bin\\atomcode.exe', 'C:\\Local\\AtomCode\\atomcode.exe']);
  const mac = globalCliPaths('darwin', { PATH: '.:/bin:/bin::relative' }, '/home/me');
  assert.equal(mac[0], '/bin/atomcode');
  assert.ok(mac.includes('/home/me/.local/bin/atomcode'));
  assert.ok(mac.includes('/opt/homebrew/bin/atomcode'));
  assert.equal(mac.filter(p => p === '/bin/atomcode').length, 1);

  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'atomcode binary '));
  try {
    const bundled = path.join(dir, 'atomcode-daemon');
    const cli = path.join(dir, 'atomcode');
    const version = '5.3.2';
    fs.writeFileSync(bundled, 'bundled');
    const hash = (file: string) => createHash('sha256').update(fs.readFileSync(file)).digest('hex');
    const fallback = { source: 'bundled', fallback: 'missing', path: bundled, cli: false, expected: { version, binaryHash: hash(bundled) } };
    const select = async (configured = '', manifest = version) => {
      const choices = [];
      for await (const choice of daemonBinaries(configured, bundled, manifest, [cli])) choices.push(choice);
      return choices;
    };
    assert.deepEqual(await select(), [fallback]);
    assert.deepEqual(await select(bundled), [{ source: 'configured', path: bundled, cli: false, expected: {} }]);
    const [custom] = await select(bundled);
    assert.equal(await matchedBinary(custom, hash(bundled)), custom);
    assert.equal(await matchedBinary(custom, 'other-build'), undefined);
    assert.equal(await matchedBinary(custom, undefined), undefined);
    if (process.platform === 'win32') return;
    assert.equal(await matchedBinary({ ...custom, path: '/dev/null' }, hash('/dev/null')), undefined);
    const script = (result: string) => fs.writeFileSync(cli,
      '#!/bin/sh\n[ "$1" = "--version" ] || exit 2\n' + result + '\n', { mode: 0o755 });
    for (const output of ['atomcode 5.3.1', 'atomcode 5.3.3', 'atomcode 5.3.2-rc1', 'other 5.3.2']) {
      script("echo '" + output + "'");
      const reason = output.startsWith('atomcode ') ? { globalVersion: output.split(' ')[1] } : 'unverified';
      assert.deepEqual(await select(), [{ ...fallback, fallback: reason }]);
    }
    script('exit 1');
    assert.deepEqual(await select(), [{ ...fallback, fallback: 'unverified' }]);
    script("echo 'atomcode 5.3.2 (9e1af88d)'");
    assert.deepEqual(await select(cli), [{ source: 'configured', path: cli, cli: true, expected: {} }]);
    assert.deepEqual((await select('', '')).map(b => b.path), [bundled]);
    const candidates = await select();
    assert.deepEqual(candidates, [
      { source: 'global', path: cli, cli: true, expected: { version, binaryHash: hash(cli) } },
      { ...fallback, fallback: 'unavailable' },
    ]);
    assert.equal(daemonIdentityMatches({ version, binary_hash: hash(bundled) }, candidates[0].expected), false);
    script("echo 'atomcode 5.3.2'");
    assert.equal((await select())[0].path, cli);

    // Installed with npm: PATH has a link to a Node script, the program is in a package.
    const scope = path.join(dir, 'lib', 'node_modules', '@atomgit.com');
    const wrapper = path.join(scope, 'atomcode', 'bin', 'atomcode.js');
    const pkg = path.join(scope, 'atomcode', 'node_modules', '@atomgit.com', `atomcode-${process.platform}-${process.arch}`);
    const program = path.join(pkg, 'bin', 'atomcode');
    fs.mkdirSync(path.dirname(wrapper), { recursive: true });
    fs.mkdirSync(path.dirname(program), { recursive: true });
    fs.writeFileSync(path.join(pkg, 'package.json'), '{}');
    fs.copyFileSync(cli, program);
    fs.writeFileSync(wrapper, "#!/bin/sh\necho 'atomcode 5.3.2'\n", { mode: 0o755 });
    fs.rmSync(cli);
    fs.symlinkSync(wrapper, cli);
    const real = fs.realpathSync(program);
    assert.deepEqual((await select())[0], {
      source: 'global', path: real, cli: true, expected: { version, binaryHash: hash(program) },
    });
    fs.rmSync(pkg, { recursive: true });
    assert.equal((await select())[0].path, cli, 'a wrapper with no program is tried as it is');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
