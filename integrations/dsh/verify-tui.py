"""Exercise /plugin over a Unix PTY with a disposable user profile."""
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import struct
import subprocess
import tempfile
import termios
import time


def terminal_text(output):
    # Terminals may wrap links in OSC 8 and reposition text with CSI.
    plain = re.sub(rb'\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]', b'', output)
    return b' '.join(plain.split())


def wait_text(fd, child, expected, timeout=90):
    deadline = time.monotonic() + timeout
    output = bytearray()
    while time.monotonic() < deadline and child.poll() is None:
        if select.select([fd], [], [], 0.2)[0]:
            output.extend(os.read(fd, 65536))
            if expected.encode() in terminal_text(output):
                return
    screen = terminal_text(output)
    raise AssertionError(f'{expected!r} did not appear: {screen[-2000:]!r}')


def main():
    binary = os.environ['ATOMCODE_BIN']
    package = 'dsh-integrations-plugin'
    with tempfile.TemporaryDirectory(prefix='dsh-tui-') as directory:
        root = Path(directory)
        home = root / 'product'
        shutil.copytree(os.environ['DSH_P0_DIST'], home / 'dsh/runtime/0.2.2-rc.3' / Path(__file__).with_name("runtime-tar.sha256").read_text().strip())
        (home / 'config.toml').write_text('default_provider="fixture"\n[providers.fixture]\ntype="openai"\n'
            'api_key="fixture"\nmodel="fixture"\nbase_url="http://127.0.0.1:1/v1"\ncontext_window=16000\n')
        index = root / 'market.json'
        index.write_text(json.dumps({'format': 1, 'title': {'en': 'Fixture'}, 'plugins': [
            {'name': package, 'versions': [{'version': '0.3.1', 'publishTimestamp': 1793145600,
                                             'source': {'type': 'npm'}}]}]}))
        env = dict(os.environ, ATOMCODE_HOME=str(home), TERM='xterm-256color')
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 180, 0, 0))
        child = subprocess.Popen([binary, '--dev', '--lang', 'en', '--no-telemetry', '--tui',
                                  '--no-mouse', '-C', str(root)], cwd=root, env=env,
                                 stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        os.close(slave)
        def command(value, expected):
            os.write(master, value.encode())
            time.sleep(0.25)
            os.write(master, b'\r')
            wait_text(master, child, expected)
        def listed():
            return subprocess.check_output([binary, '--no-telemetry', 'plugin', 'list'],
                                           cwd=root, env=env, text=True)
        try:
            wait_text(master, child, 'Ask AtomCode')
            command('/plugin marketplace dsh-index ' + index.as_uri(), '--registry https://registry.npmjs.org/')
            command('/plugin install dsh:' + package + '@0.3.1 --registry https://registry.npmjs.org/',
                    'in the DSH profile')
            assert 'dsh:' + package + '  requires trust' in listed()
            command('/plugin trust dsh:' + package, 'package trusted')
            assert 'dsh:' + package + '  trusted' in listed()
            command('/plugin untrust dsh:' + package, 'approval required')
            assert 'dsh:' + package + '  requires trust' in listed()
            command('/plugin uninstall dsh:' + package, 'from the DSH profile')
            assert 'dsh:' + package not in listed()
        finally:
            os.close(master)
            child.terminate()
            child.wait(timeout=10)
        print('TUI index, install, trust, revoke and uninstall passed.')


if __name__ == '__main__':
    main()
