"""Keep one TUI session open across a separate WebUI profile mutation."""
import importlib.util
import json
import os
import pty
import struct
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import fcntl
import termios

helper = importlib.util.spec_from_file_location("tui_probe", Path(__file__).with_name("verify-tui.py"))
probe = importlib.util.module_from_spec(helper)
helper.loader.exec_module(probe)

def main():
    root = Path(sys.argv[1])
    home = Path(os.environ["ATOMCODE_HOME"])
    seen = []
    class Model(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_POST(self):
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            greeting = "dsh_greet" in [t["function"]["name"] for t in request.get("tools", [])]
            if greeting:
                seen.append(request)
            text = "LIVEPROBE" + str(len(seen))
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            chunk = {"id":"probe", "choices":[{"index":0, "delta":{"role":"assistant","content":text},"finish_reason":"stop"}]}
            self.wfile.write(("data: " + json.dumps(chunk) + "\n\ndata: [DONE]\n\n").encode())
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        (home/"config.toml").write_text('default_provider="probe"\n[providers.probe]\ntype="openai"\n'
            'api_key="fixture"\nmodel="probe"\ncontext_window=32000\nbase_url="http://127.0.0.1:' +
            str(server.server_port) + '/v1"\n')
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 42, 180, 0, 0))
        child = subprocess.Popen([os.environ["ATOMCODE_BIN"], "--dev","--lang","en","--no-telemetry",
            "--tui","--no-mouse","-C",str(root)], cwd=root, env=dict(os.environ,TERM="xterm-256color"),
            stdin=slave,stdout=slave,stderr=slave,start_new_session=True)
        os.close(slave)
        try:
            probe.wait_text(master, child, "Ask AtomCode")
            for n in (1, 2):
                os.write(master, ("verify live request " + str(n)).encode())
                time.sleep(0.25)
                os.write(master,b"\r")
                probe.wait_text(master, child, "LIVEPROBE" + str(n), 25)
                if n == 1:
                    (root/"tui-ready").touch()
                    deadline = time.monotonic() + 120
                    while not (root/"web-install-complete").exists():
                        if time.monotonic() >= deadline: raise TimeoutError("WebUI install")
                        time.sleep(0.1)
            assert len(seen) == 2
            assert any("verify live request 1" in str(msg.get("content")) for msg in seen[1]["messages"])
            print("The same live TUI session offered DSH tools before and after the WebUI install.")
        finally:
            os.close(master)
            child.terminate()
            child.wait(timeout=10)
            server.shutdown()

if __name__ == "__main__":
    main()
