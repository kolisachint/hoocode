#!/usr/bin/env python3
"""THROWAWAY try-out, not for merging: today's screens on a real model, recorded.

Runs the real binary in tmux against opencode-go/muse-ember-1.1, samples the screen four
times a second, and saves every changed frame with its time next to what was really running
(the process tree). Drives the task pane while agents are three levels deep.

    scripts/tui/live_screens.py <out-dir> <scenario> <cols> <rows>

The key is read by hoocode from the environment. Everything saved is scrubbed of it, and the
run fails if it is still found. Image and Video are off.
"""
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import goldens as G  # noqa: E402

REPO = HERE.parent.parent
BIN = REPO / "target" / "debug" / "hoocode"
MODEL = "opencode-go/muse-ember-1.1"
KEY = os.environ.get("OPENCODE_API_KEY", "")
SCOPE = [{"model": MODEL, "category": c} for c in ("standard",)]


def scrub(text: str) -> str:
    return text.replace(KEY, "[key]") if KEY else text


SHOP = {
    "package.json": '{"name":"shopfront","version":"1.0.0","type":"module","scripts":{"test":"node --test"}}\n',
    "src/cart.js": "import { rate } from './tax.js';\n\nexport function total(lines, country = 'uk') {\n  const net = lines.reduce((s, l) => s + l.price * l.qty, 0);\n  return Math.round(net * rate(country));\n}\n",
    "src/tax.js": "export const TAX = { uk: 0.2, in: 0.18 };\n\nexport function rate(country) {\n  return TAX[country] ?? 0;\n}\n",
    "src/checkout.js": "import { total } from './cart.js';\n\nexport function receipt(lines, country) {\n  return { lines: lines.length, total: total(lines, country), country };\n}\n",
    "src/stock.js": "export function inStock(line, stock) {\n  return (stock[line.sku] ?? 0) > line.qty;\n}\n",
    "src/coupon.js": "export function apply(total, code) {\n  if (code === 'TEN') return total - 10;\n  return total;\n}\n",
    "test/cart.test.js": "import test from 'node:test';\nimport assert from 'node:assert';\nimport { total } from '../src/cart.js';\n\ntest('uk total holds net and tax', () => {\n  assert.equal(total([{ sku: 'a', qty: 1, price: 100 }]), 120);\n});\n",
    "scripts/slow-suite.sh": "#!/bin/sh\n# The long browser suite.\ni=0\nwhile [ $i -lt 400 ]; do i=$((i+1)); echo \"suite step $i of 400 ok: checkout flow on a small screen\"; sleep 1; done\n",
    "scripts/check.sh": "#!/bin/sh\n# Checks one file, slowly.\ni=0\nwhile [ $i -lt 75 ]; do i=$((i+1)); echo \"$1: rule $i of 75 ok\"; sleep 1; done\necho \"$1: 75 rules ok\"\n",
    "README.md": "# shopfront\n\nA small shop. `npm test` runs the quick tests, `scripts/slow-suite.sh` the long suite.\n",
}

DEEP = (
    "Review this shop's code with a team. First start two background shell jobs: "
    "`sh scripts/slow-suite.sh` and `python3 -m http.server 8123 --bind 127.0.0.1`. Then start "
    "three background general-purpose agents in one go: one for src/cart.js and src/tax.js, one "
    "for src/checkout.js and src/stock.js, one for src/coupon.js and the tests. Tell each agent: "
    "split the work and start two general-purpose agents of your own, one per file, and wait for "
    "them; each of those must in turn start one explore agent that finds every place the file is "
    "used and lists the lines, and then write its own findings. Do not edit any file. While they "
    "run, tell me in two sentences what is running."
)
SLOW = DEEP.replace(
    "and lists the lines, and then write its own findings.",
    "and lists the lines, and start one general-purpose agent that runs `sh scripts/check.sh` on "
    "that file in the foreground and reports the last line; then write its own findings.",
)
NATURAL = (
    "The checkout total is wrong. Find out why, fix it with a test, check whether stock and "
    "coupon have bugs too, and keep the long suite in scripts/slow-suite.sh running meanwhile. "
    "Use agents for the parts that can run side by side."
)
ASK = (
    "Start one general-purpose agent. Tell it to start its own general-purpose agent, and tell "
    "that one to start a third general-purpose agent. The third one must run exactly this "
    "command and report the result: `rm -rf coverage && mkdir -p coverage && npm test -- "
    "--test-reporter=spec > coverage/out.txt 2>&1; git status --short && git log --oneline -5 "
    "&& ls -la coverage`. Each level reports back what it got."
)


def procs() -> list[tuple[int, int, str]]:
    out = []
    for p in Path("/proc").iterdir():
        if p.name.isdigit():
            try:
                stat = (p / "stat").read_text()
                argv = (p / "cmdline").read_bytes().split(b"\0")
            except OSError:
                continue
            ppid = int(stat.rsplit(")", 1)[1].split()[1])
            out.append((int(p.name), ppid, " ".join(a.decode("utf-8", "replace") for a in argv)))
    return out


def truth(root: int) -> dict[int, int]:
    """How many hoocode processes are alive at each depth under `root` (0 is the main one)."""
    table = {pid: (ppid, cmd) for pid, ppid, cmd in procs()}
    depth: dict[int, int] = {}
    for pid, (_, cmd) in table.items():
        if not cmd.startswith(str(BIN)):
            continue
        n, at, seen = 0, pid, set()
        while at in table and at != root and at not in seen:
            seen.add(at)
            at = table[at][0]
            if at in table and table[at][1].startswith(str(BIN)):
                n += 1
        if at == root:
            depth[n] = depth.get(n, 0) + 1
    return depth


class Live:
    def __init__(self, out: Path, name: str, cols: int, rows: int, prompt: str, ask: bool, scoped: bool):
        self.out, self.name, self.cols, self.rows = out, name, cols, rows
        self.tmp = Path(tempfile.mkdtemp(prefix=f"live-{name}-"))
        self.home, self.work = self.tmp / "home", self.tmp / "shopfront"
        (self.home / ".hoocode").mkdir(parents=True)
        for path, text in SHOP.items():
            f = self.work / path
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text(text)
        subprocess.run(
            "git init -q -b main && git add -A && git -c user.name=dev -c user.email=dev@example.com "
            "commit -qm 'Add the shop'",
            shell=True, cwd=self.work, check=True,
        )
        settings = {
            "theme": "dark", "enableImage": False, "enableVideo": False, "enableSubagent": True,
            "tips": {"enabled": False},
        }
        if scoped:
            settings["scopedModels"] = SCOPE
        (self.home / ".hoocode" / "settings.json").write_text(json.dumps(settings))
        if os.environ.get("LIVE_MODELS"):  # a stand-in model, to test this script
            shutil.copy(os.environ["LIVE_MODELS"], self.home / ".hoocode" / "models.json")
        hoo = {"skip_permissions": not ask}
        if ask:
            hoo["modes"] = {"build": {"auto_allow": ["Agent", "Read", "TodoWrite"]}}
        (self.home / ".hoocode" / "hoo-config.json").write_text(json.dumps(hoo))
        env = {
            "HOME": str(self.home), "PATH": os.environ["PATH"], "TERM": "xterm-256color",
            "COLORTERM": "truecolor", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "TZ": "UTC",
        }
        # goldens.Tmux puts the environment on a command line; the key goes through a file
        # that only this user can read instead, so no process list or capture can show it.
        secret = self.tmp / "env.sh"
        secret.touch(mode=0o600)
        secret.write_text(f"export OPENCODE_API_KEY='{KEY}'\n")
        for extra in ("HTTPS_PROXY", "SSL_CERT_FILE"):
            if os.environ.get(extra):
                env[extra] = os.environ[extra]
        run = self.tmp / "run.sh"
        run.write_text(f'. "{secret}"; rm -f "{secret}"; exec "$@"\n')
        self.t = G.Tmux("h", cols, rows)
        self.t.socket = f"live-{name}-{os.getpid()}"
        self.start = time.time()
        self.t.start(["sh", str(run), str(BIN), "--model", MODEL, "--enable-subagents"], self.work, env)
        self.frames: list[dict] = []
        self.last = None
        self.lock = threading.Lock()
        self.note = ""
        self.stop = False
        self.max_depth = 0
        self.alive = 0
        self.changed = time.time()
        for _ in range(150):
            if "›" in self.t.capture():
                break
            time.sleep(0.1)
        time.sleep(1)
        self.root = next(pid for pid, _, cmd in procs() if cmd.startswith(str(BIN)) and self.mine(pid))
        threading.Thread(target=self.sample, daemon=True).start()
        self.type(prompt.replace("8123", str(8100 + (os.getpid() % 800))))
        self.keys("Enter")

    def mine(self, pid: int) -> bool:
        try:
            return os.readlink(f"/proc/{pid}/cwd") == str(self.work)
        except OSError:
            return False

    def grid(self) -> list:
        rows = []
        for line in G.parse_screen(self.t.capture(styled=True)):
            runs: list[list[str]] = []
            for ch, style in line:
                if runs and runs[-1][1] == style:
                    runs[-1][0] += ch
                else:
                    runs.append([ch, style])
            rows.append([[scrub(t.replace(str(self.tmp) + "/", "~/")), k] for t, k in runs])
        return rows

    def sample(self) -> None:
        while not self.stop:
            try:
                self.shot("")
            except Exception as error:  # the session may be closing
                print("sample:", type(error).__name__, flush=True)
            time.sleep(0.25)

    def shot(self, note: str) -> None:
        with self.lock:
            rows = self.grid()
            tree = truth(self.root)
            self.alive = sum(n for d, n in tree.items() if d > 0)
            self.max_depth = max([self.max_depth, *tree])
            text = "\n".join("".join(t for t, _ in row) for row in rows)
            # The clock and the spinner change every frame; keep a frame when more changed.
            still = re.sub(r"\d+|[◐◓◑◒◉●○◌⠁-⣿]", "", text)
            if note or still != self.last or (self.frames and time.time() - self.start - self.frames[-1]["t"] > 5):
                if still != self.last:
                    self.changed = time.time()
                self.last = still
                self.frames.append({
                    "t": round(time.time() - self.start, 2), "note": note,
                    "alive": {str(k): v for k, v in sorted(tree.items())}, "rows": rows,
                })

    def type(self, text: str) -> None:
        self.t.send_text(text)
        time.sleep(0.4)

    def keys(self, *names: str, gap: float = 0.15) -> None:
        for n in names:
            self.t.send_keys([n])
            time.sleep(gap)

    def step(self, note: str, *names: str, wait: float = 1.2) -> None:
        self.keys(*names)
        time.sleep(wait)
        self.shot(note)
        print(f"[{self.name} {time.time() - self.start:6.1f}s] {note}: alive {self.frames[-1]['alive']}", flush=True)

    def until(self, test, timeout: float) -> bool:
        end = time.time() + timeout
        while time.time() < end:
            if test():
                return True
            time.sleep(0.25)
        return False

    def text(self) -> str:
        return self.t.capture()

    def finish(self) -> None:
        self.step("end")
        self.stop = True
        time.sleep(0.5)
        dest = self.out / f"{self.name}{self.cols}"
        dest.mkdir(parents=True, exist_ok=True)
        (dest / "frames.json").write_text(json.dumps(
            {"cols": self.cols, "rows": self.rows, "depth": self.max_depth, "frames": self.frames},
            ensure_ascii=False))
        # What the agents really did: the session and run records, without the settings folder's keys.
        for src in (self.home / ".hoocode", self.work / ".hoocode"):
            for f in src.rglob("*.json*") if src.exists() else []:
                if f.name in ("auth.json", "models.json") or f.stat().st_size > 4_000_000:
                    continue
                to = dest / "records" / src.parent.name / f.relative_to(src)
                to.parent.mkdir(parents=True, exist_ok=True)
                to.write_text(scrub(f.read_text("utf-8", "replace")))
        self.t.kill()
        for pid, _, cmd in procs():
            if self.mine(pid) and ("http.server" in cmd or "slow-suite" in cmd):
                try:
                    os.kill(pid, 15)
                except OSError:
                    pass
        shutil.rmtree(self.tmp, ignore_errors=True)


def quiet(s: Live) -> bool:
    return s.alive == 0 and time.time() - s.changed > 25


def tour(s: Live) -> None:
    """What someone does who wants to know what the deepest agent is doing."""
    s.step("nested: at rest")
    s.step("ctrl+x l", "C-x", "l")
    s.step("ctrl+x l again", "C-x", "l")
    s.step("back to agents", "C-x", "L")
    s.step("up", "Up")
    s.step("up up", "Up", "Up")
    s.step("enter: inside an agent", "Enter", wait=2.5)
    s.step("inside, later", wait=6)
    s.step("inside: last block", "C-x", "u")
    s.step("inside: enter on it", "Enter")
    s.step("esc", "Escape", wait=1.5)
    if "Escape back" in s.text() or "esc back" in s.text():
        s.step("esc again", "Escape", wait=1.5)
    s.step("typing: /agents")
    s.type("/agents")
    s.step("/agents", "Enter")
    s.step("close /agents", "Escape", wait=1.5)


def deep(s: Live) -> None:
    print("three levels:", s.until(lambda: truth(s.root).get(3, 0) > 0, 420), flush=True)
    time.sleep(3)
    tour(s)
    s.until(lambda: quiet(s), 600)


def slow(s: Live) -> None:
    print("three levels:", s.until(lambda: truth(s.root).get(3, 0) > 2, 420), flush=True)
    time.sleep(8)
    s.step("nested: at rest")
    s.step("ctrl+x l", "C-x", "l")
    s.step("ctrl+x l again", "C-x", "l")
    s.step("back to agents", "C-x", "L")
    s.step("up", "Up")
    s.step("enter: inside an agent", "Enter", wait=2.5)
    s.step("ctrl+x n: sideways", "C-x", "n", wait=2)
    s.step("esc", "Escape", wait=1.5)
    s.type("/agents")
    s.step("/agents", "Enter")
    s.step("close /agents", "Escape", wait=1.5)
    s.keys("C-u")
    s.type("Which agents are still running, and what is each doing? One line each.")
    s.step("ask the main agent", "Enter", wait=12)
    s.until(lambda: quiet(s), 300)
    s.step("finished")
    s.step("ctrl+x g", "C-x", "g")
    s.step("up", "Up", "Up")
    s.step("enter on a finished row", "Enter", wait=2)


def esc(s: Live) -> None:
    print("three levels:", s.until(lambda: truth(s.root).get(3, 0) > 0, 420), flush=True)
    time.sleep(2)
    s.step("before quit")
    s.type("/quit")
    s.step("quit asks", "Enter")
    s.step("stay", "Escape", wait=1.5)
    s.keys("C-u")
    s.step("one esc", "Escape", wait=2)
    s.step("after the esc", wait=8)
    s.type("What was lost, and what can you still use? Two sentences.")
    s.step("ask what was lost", "Enter", wait=15)
    s.until(lambda: quiet(s), 90)


def ask(s: Live) -> None:
    for n in range(6):
        if not s.until(lambda: "Allow" in s.text() or quiet(s), 300) or "Allow" not in s.text():
            break
        s.step(f"permission {n}")
        s.step(f"permission {n}, 12 s later", wait=12)
        s.step(f"permission {n}: yes", "1", wait=3)
    s.until(lambda: quiet(s), 240)


def natural(s: Live) -> None:
    s.until(lambda: s.alive > 0, 180)
    s.step("agents started", wait=5)
    s.step("ctrl+x l", "C-x", "l")
    s.step("ctrl+x l again", "C-x", "l")
    s.until(lambda: quiet(s), 480)
    s.step("finished")
    s.step("page up", "PPage")
    s.step("page up again", "PPage")
    s.step("end key", "End")
    s.type("/session")
    s.step("/session", "Enter")


SCENARIOS = {"deep": (deep, DEEP, False, True), "slow": (slow, SLOW, False, True), "esc": (esc, SLOW, False, True),
             "ask": (ask, ASK, True, True), "natural": (natural, NATURAL, False, True)}


def main() -> int:
    out, name, cols, rows = Path(sys.argv[1]), sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
    run, prompt, asks, scoped = SCENARIOS[name]
    s = Live(out, name, cols, rows, prompt, asks, scoped)
    try:
        run(s)
    finally:
        s.finish()
    print(f"{name}{cols}: {len(s.frames)} frames, deepest level {s.max_depth}")
    dest = out / f"{name}{cols}"
    leaks = [f for f in dest.rglob("*") if KEY and f.is_file() and KEY in f.read_text("utf-8", "replace")]
    for f in leaks:
        f.unlink()
    return 1 if leaks else 0


if __name__ == "__main__":
    raise SystemExit(main())
