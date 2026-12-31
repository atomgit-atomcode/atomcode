"""Unix PTY startup regressions. Build target/debug/atomcode before running."""
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import struct
import subprocess
import tempfile
import termios
import time
import unittest


EXE = Path(__file__).resolve().parents[2] / "target/debug/atomcode"
FLUSH = b"\x1b[?2026l"
KITTY = b"\x1b_Gi=53101;OK\x1b\\"
LIGHT = (b"\x1b]10;#101010\x07\x1b]11;#fafafa\x07"
         + b"".join(b"\x1b]4;%d;#808080\x07" % i for i in range(16)))


class TerminalStartup(unittest.TestCase):
    def startup(self, delay, remote=False):
        with tempfile.TemporaryDirectory() as home:
            env = dict(PATH="/usr/bin:/bin", HOME=home, ATOMCODE_HOME=home + "/data",
                       TERM="xterm-256color", LANG="en_US.UTF-8", ATOMCODE_OFFLINE="on")
            if remote:
                env["SSH_TTY"] = "/dev/pts/1"
            master, slave = pty.openpty()
            self.addCleanup(os.close, master)
            self.addCleanup(os.close, slave)
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 110, 0, 0))
            old = termios.tcgetattr(slave)
            child = subprocess.Popen([EXE, "--dev", "--no-telemetry"], cwd=home,
                                     stdin=slave, stdout=slave, stderr=slave,
                                     env=env, start_new_session=True)
            buf = bytearray()

            def drain_until(end, marker=None):
                while time.monotonic() < end:
                    if not select.select([master], [], [], max(0, end - time.monotonic()))[0]:
                        break
                    buf.extend(os.read(master, 65536))
                    if marker and marker in buf:
                        return

            try:
                drain_until(time.monotonic() + 10, b"]4;15;?")
                start = time.monotonic()
                self.assertIn(b"]4;15;?", buf)
                self.assertEqual(b"\x1b_Gi=53101,a=q" in buf, not remote)
                # Drain the provisional frame while waiting to reply. A full
                # PTY buffer would otherwise block the very loop under test.
                drain_until(start + delay)
                os.write(master, LIGHT if remote else KITTY + LIGHT)
                drain_until(start + 0.5)
                frames = [frame for frame in buf.split(FLUSH)[:-1] if b"AtomCode" in frame]
                self.assertTrue(frames, "no complete main screen")
                os.write(master, b"\x03")
                drain_until(time.monotonic() + 0.1)
                if child.poll() is None:
                    os.write(master, b"\x03")
                self.assertEqual(child.wait(timeout=5), 0)
                self.assertEqual(termios.tcgetattr(slave), old)
                # Tips vary. Compare the title colour across complete paints.
                return [re.search(rb"\x1b\[([0-9;]*38;5;\d+)m", frame)[1] for frame in frames]
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()

    def test_local_repaints_only_for_a_reply_inside_the_query_window(self):
        light = self.startup(0)[0]
        delayed = self.startup(0.130)
        self.assertNotEqual(delayed[0], light)
        self.assertEqual(delayed[-1], light)
        self.assertNotIn(light, self.startup(0.260))

    def test_remote_waits_for_the_palette_before_the_first_frame(self):
        light = self.startup(0, remote=True)[0]
        self.assertEqual(self.startup(0.130, remote=True)[0], light)
        self.assertNotEqual(self.startup(0.260, remote=True)[0], light)


if __name__ == "__main__":
    unittest.main()
