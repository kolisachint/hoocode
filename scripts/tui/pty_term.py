"""THROWAWAY: a terminal without tmux. The app runs on a real pseudo terminal; pyte keeps its screen."""
import fcntl, os, pty, struct, termios, threading

import pyte

KEYS = {"Enter": "\r", "Escape": "\x1b", "Up": "\x1b[A", "Down": "\x1b[B", "Right": "\x1b[C", "Left": "\x1b[D",
        "PPage": "\x1b[5~", "NPage": "\x1b[6~", "End": "\x1b[F", "Home": "\x1b[H", "Space": " ", "Tab": "\t"}


class Screen(pyte.Screen):
    def report_device_attributes(self, *a, **k): pass
    def report_device_status(self, *a, **k): pass
    def set_margins(self, *a, **k):
        k.pop("private", None); super().set_margins(*a, **k)


class PtyTerm:
    def __init__(self, cols, rows):
        self.cols, self.rows, self.lock = cols, rows, threading.Lock()
        self.screen = Screen(cols, rows); self.stream = pyte.ByteStream(self.screen)

    def start(self, argv, cwd, env):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(cwd); os.execvpe(argv[0], argv, env)
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", self.rows, self.cols, 0, 0))
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        import re
        skip = re.compile(rb"\x1b\[[>=<?][0-9;]*[umc]|\x1b_[^\x1b]*\x1b\\|\x1b\[[0-9;]* q")
        while True:
            try: data = os.read(self.fd, 65536)
            except OSError: return
            if not data: return
            with self.lock: self.stream.feed(skip.sub(b"", data))

    def send_text(self, text): os.write(self.fd, text.encode())

    def send_keys(self, keys):
        for k in keys:
            os.write(self.fd, (KEYS.get(k) or (chr(ord(k[2].lower()) - 96) if k.startswith("C-") else k)).encode())

    def grid(self):
        color = lambda c: f"#{c}" if len(c) == 6 and c != "yellow" else ""
        with self.lock:
            out = []
            for y in range(self.rows):
                runs = []
                for x in range(self.cols):
                    ch = self.screen.buffer[y][x]
                    st = " ".join(s for s in (f"fg={color(ch.fg)}" if color(ch.fg) else "", f"bg={color(ch.bg)}" if color(ch.bg) else "",
                                              "bold" if ch.bold else "", "inverse" if ch.reverse else "") if s)
                    if runs and runs[-1][1] == st: runs[-1][0] += ch.data
                    else: runs.append([ch.data, st])
                out.append(runs)
            return out

    def capture(self, styled=False, history=False):
        return "\n".join("".join(t for t, _ in row).rstrip() for row in self.grid())

    def kill(self):
        try: os.kill(self.pid, 15)
        except OSError: pass
