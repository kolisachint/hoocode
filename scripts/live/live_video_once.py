#!/usr/bin/env python3
"""One real video with hoocode's Video tool, in the terminal app. Approves exactly one call, and
only when the card shows 5 seconds and at most 120 credits. Throwaway script, never merged."""
import base64, json, os, pathlib, re, subprocess, sys, tempfile, time

binary, model = sys.argv[1], sys.argv[2]
extra = sys.argv[3:]
PROMPT = "Make a five second video of a barn owl on a mossy branch at dusk, slowly blinking."
root = pathlib.Path(tempfile.mkdtemp(prefix="lv-", dir="/tmp"))
home, work = root / "home", root / "work"
(home / ".hoocode").mkdir(parents=True); work.mkdir()
models = os.environ.get("REHEARSE_MODELS")
if models:
    (home / ".hoocode/models.json").write_text(models)
(home / ".hoocode/settings.json").write_text(json.dumps({"tips": {"enabled": False}, "enableImage": False}))
S = f"lv{os.getpid()}"

def tmux(*a):
    return subprocess.run(["tmux", *a], capture_output=True, text=True, check=True).stdout

def screen():
    return tmux("capture-pane", "-t", S, "-p")

def show(title):
    print(f"== {title} ({time.strftime('%H:%M:%S')})")
    print("\n".join(l.rstrip() for l in screen().splitlines() if l.strip()), flush=True)

def wait(pattern, seconds):
    end = time.time() + seconds
    while time.time() < end:
        if re.search(pattern, screen()):
            return True
        time.sleep(0.5)
    return False

env = {**os.environ, "HOME": str(home), "TERM": "xterm-256color", "LANG": "C.UTF-8"}
subprocess.run(["tmux", "new-session", "-d", "-s", S, "-x", "130", "-y", "42", "-c", str(work),
                " ".join([binary, "--model", model, *extra])], env=env, check=True)
code = 1
try:
    time.sleep(5)
    show("start")
    tmux("send-keys", "-t", S, "-l", PROMPT); time.sleep(0.6); tmux("send-keys", "-t", S, "Enter")
    if not wait(r"Allow Video", 120):
        show("no question"); raise SystemExit("the Video question never came; nothing was made")
    time.sleep(1)
    show("the question")
    card = screen()[screen().index("Allow Video"):]
    credits = [int(n.replace(",", "")) for n in re.findall(r"([\d,]+) credits", card)]
    if not credits or max(credits) > 120 or not re.search(r"\b5 ?s", card):
        tmux("send-keys", "-t", S, "Escape")
        raise SystemExit(f"the card does not say 5 s and at most 120 credits ({credits}); nothing was made")
    tmux("send-keys", "-t", S, "1")
    print("== approved once", flush=True)
    last, started, files = "", time.time(), []
    while time.time() - started < 420:
        now = screen()
        if re.sub(r"[\d.]+m? ?\d*s", "", now) != last:
            last = re.sub(r"[\d.]+m? ?\d*s", "", now)
            show(f"{time.time() - started:.0f}s")
        if "Allow Video" in now and time.time() - started > 5:
            tmux("send-keys", "-t", S, "Escape"); print("== refused a second call")
        files = sorted(home.rglob("videos/*.mp4"))
        if files and time.time() - started > 10:
            break
        time.sleep(3)
    time.sleep(20)
    show("after the file arrived")
    for f in sorted(home.rglob("videos/*.json")):
        print("record", f.name, re.sub(r"https?://[^\"]+", "<url>", f.read_text())[:900])
    if not files:
        raise SystemExit("no video file")
    f = files[0]
    print("file", f.relative_to(home), f.stat().st_size)
    print(subprocess.run(["ffprobe", "-v", "error", "-show_entries", "stream=codec_name,width,height,avg_frame_rate,nb_frames:format=duration", "-of", "json", str(f)], capture_output=True, text=True).stdout)
    print("decode errors:", repr(subprocess.run(["ffmpeg", "-v", "error", "-i", str(f), "-f", "null", "-"], capture_output=True, text=True).stderr[:300]))
    print("-----BEGIN MP4"); print(base64.encodebytes(f.read_bytes()).decode(), end=""); print("-----END MP4")
    code = 0
finally:
    subprocess.run(["tmux", "kill-session", "-t", S], capture_output=True)
sys.exit(code)
