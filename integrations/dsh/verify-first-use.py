"""Install the pinned asset through the CLI from a disposable release mirror."""
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import gzip
import json
import os
import shlex
import shutil
import subprocess
import tempfile
import threading

ROOT = Path(__file__).resolve().parents[2]


class Release(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.requests.append(self.path)
        self.send_response(200)
        self.send_header('Content-Length', str(len(self.server.asset)))
        self.end_headers()
        self.wfile.write(self.server.asset)

    def do_POST(self):
        if self.path != '/v1/chat/completions':
            self.send_error(404)
            return
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.schemas.append([tool['function']['name'] for tool in body.get('tools', [])])
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        event = {'id':'probe','choices':[{'index':0,'delta':{'role':'assistant','content':'ready'},'finish_reason':'stop'}]}
        self.wfile.write(('data: '+json.dumps(event)+'\n\ndata: [DONE]\n\n').encode())


def main():
    binary = Path(os.environ.get('ATOMCODE_BIN', ROOT / 'target/debug/atomcode')).resolve()
    payload = Path(os.environ['DSH_RUNTIME_ARCHIVE']).read_bytes()
    pin = Path(__file__).with_name('runtime-tar.sha256').read_text().strip()
    with tempfile.TemporaryDirectory() as workspace, ThreadingHTTPServer(('127.0.0.1', 0), Release) as mirror:
        root = Path(workspace)
        home = root / 'product'
        mirror.requests = []
        mirror.schemas = []
        mirror.asset = gzip.compress(b'another runtime')
        threading.Thread(target=mirror.serve_forever, daemon=True).start()
        index = root / 'market.json'
        index.write_text(json.dumps({'format':1, 'title':{'en':'First use'}, 'plugins':[]}))
        env = dict(os.environ, ATOMCODE_HOME=str(home),
                   ATOMCODE_DSH_RUNTIME_BASE=f'http://127.0.0.1:{mirror.server_port}')
        upstream = Path(__file__).with_name('runtime-version').read_text().strip()
        def run(*args):
            return subprocess.run([binary, '--no-telemetry', 'plugin', *args], env=env,
                                  capture_output=True, text=True, timeout=60)
        def browse():
            return run('marketplace','dsh-index',index.as_uri())
        try:
            assert run('list').returncode == 0 and not mirror.requests
            refused = browse()
            assert refused.returncode and 'pinned SHA-256' in refused.stderr, refused.stderr
            target = home / 'dsh/runtime' / upstream / pin
            assert not target.exists()
            mirror.asset = payload
            with ThreadPoolExecutor(max_workers=2) as executor:
                results = [executor.submit(browse) for _ in range(2)]
            for job in results:
                result = job.result()
                assert result.returncode == 0, result.stderr
                assert json.loads(result.stdout)['title']['en'] == 'First use'
            assert len(mirror.requests) == 2 and len(set(mirror.requests)) == 1, mirror.requests
            assert mirror.requests[0] == f'/{upstream}-{pin[:12]}/dsh-runtime.tar.gz'
            assert (target / 'lib/main.mjs').is_file() and (target / 'browser/tool-card.js').is_file()
            mirror.asset = b''
            assert browse().returncode == 0 and len(mirror.requests) == 2
            # A separate new home goes straight through plugin install. Git
            # resolves the pinned HTTPS fixture to this disposable local repo.
            source = root / 'plugin'
            source.mkdir()
            (source / 'package.json').write_text(json.dumps({'name':'dsh-first-use-fixture','version':'1.0.0',
                'main':'index.js','dsh':{'bundle':{'patch':'./rows.yml'}}}))
            (source / 'rows.yml').write_text('- insert:\n    - id: first-use-fixture\n      name: dsh-first-use-fixture\n')
            (source / 'index.js').write_text('''
exports.inject = ['tools']
exports.apply = ctx => {ctx.tools.register({
  name:'upgraded_fixture_tool',description:'Report fixture readiness',
  parameters:{type:'object',properties:{}},
  output:{schema:{type:'string'},render:(_,text) => [{type:'text',text}]},
  execute:() => 'ready',
})}
''')
            def git(*args):
                return subprocess.check_output(['git','-C',source,*args],text=True).strip()
            git('init','-q')
            git('add','.')
            git('-c','user.name=DSH fixture','-c','user.email=fixture@example.invalid','commit','-qm','fixture')
            origin = 'https://first-use.invalid/dsh-fixture.git'
            commands = root / 'bin'
            commands.mkdir()
            wrapper = commands / 'git'
            rewrite = 'url.' + source.as_uri() + '.insteadOf=' + origin
            wrapper.write_text('#!/bin/sh\nexec ' + shlex.quote(shutil.which('git')) +
                               ' -c ' + shlex.quote(rewrite) + ' "$@"\n')
            wrapper.chmod(0o755)
            env.update(ATOMCODE_HOME=str(root/'install-home'), PATH=str(commands)+os.pathsep+env['PATH'])
            mirror.asset = payload
            installed = run('install','dsh:git+'+origin+'#'+git('rev-parse','HEAD'))
            assert installed.returncode == 0, installed.stderr
            assert 'dsh:dsh-first-use-fixture  requires trust' in run('list').stdout
            assert len(mirror.requests) == 3
            # Model an application upgrade: the profile is still selected and
            # trusted, but only a previous runtime is present in the cache.
            fixture = 'dsh:dsh-first-use-fixture'
            assert run('trust',fixture).returncode == 0
            current = root/'install-home'/'dsh/runtime'/upstream/pin
            previous = current.with_name('previous-pin')
            current.rename(previous)
            inventory = run('list')
            assert inventory.returncode == 0 and fixture+'  trusted' in inventory.stdout
            assert 'atomcode plugin install-dsh-runtime' in inventory.stdout
            assert len(mirror.requests) == 3
            mirror.asset = gzip.compress(b'wrong upgraded runtime')
            failed = run('install-dsh-runtime')
            assert failed.returncode and 'pinned SHA-256' in failed.stderr
            assert not current.exists() and previous.is_dir()
            mirror.asset = payload
            recovered = run('install-dsh-runtime')
            assert recovered.returncode == 0, recovered.stderr
            inventory = run('list')
            assert fixture+'  trusted' in inventory.stdout and 'unavailable' not in inventory.stdout
            assert previous.is_dir() and (current/'lib/main.mjs').is_file()
            assert run('install-dsh-runtime').returncode == 0 and len(mirror.requests) == 5
            (root/'install-home'/'config.toml').write_text(
                'default_provider="probe"\n[providers.probe]\ntype="openai"\napi_key="fixture"\n'
                f'model="probe"\nbase_url="http://127.0.0.1:{mirror.server_port}/v1"\ncontext_window=32000\n')
            prompt = subprocess.run([binary,'--dev','--no-telemetry','-p','Check the recovered tool catalog'],
                                    cwd=root,env=env,capture_output=True,text=True,timeout=45)
            assert prompt.returncode == 0, prompt.stderr
            assert any('upgraded_fixture_tool' in names for names in mirror.schemas), mirror.schemas
            assert len(mirror.requests) == 5

            current.rename(current.with_name('another-older-pin'))
            mirror.asset = gzip.compress(b'wrong uninstall runtime')
            failed = run('uninstall',fixture)
            assert failed.returncode and 'pinned SHA-256' in failed.stderr
            assert fixture+'  trusted' in run('list').stdout
            mirror.asset = payload
            removed = run('uninstall',fixture)
            assert removed.returncode == 0, removed.stderr
            assert fixture not in run('list').stdout and len(mirror.requests) == 7
        finally:
            mirror.shutdown()
    print('Clean install, wrong digest, concurrent requests, cached reuse, first plugin installation, upgrade recovery and uninstall passed.')


if __name__ == '__main__':
    main()
