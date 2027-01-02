#!/usr/bin/env python3
"""One real video with hoocode's Video tool, in the terminal app: 2 seconds, or 1 second when the
account's credits cover only that. Approves one call per length, and only when the card shows that
length and its price. Stops for good once a file exists or anything may have been charged.
Throwaway script, never merged."""
import base64, json, os, pathlib, re, subprocess, sys, tempfile, time

binary, model, extra = sys.argv[1], sys.argv[2], sys.argv[3:]
WORDS = {2: "two", 1: "one"}
PER_SECOND = 24


def attempt(seconds):
    """Returns ("file", path), ("refused", credits available or None) or ("stop", why)."""
    root = pathlib.Path(tempfile.mkdtemp(prefix="lv-", dir="/tmp"))
    home, work = root / "home", root / "work"
    (home / ".hoocode").mkdir(parents=True)
    work.mkdir()
    settings = {"tips": {"enabled": False}, "enableImage": False}
    (home / ".hoocode/settings.json").write_text(json.dumps(settings))
    if os.environ.get("REHEARSE_MODELS"):
        (home / ".hoocode/models.json").write_text(os.environ["REHEARSE_MODELS"])
    name = f"lv{os.getpid()}-{seconds}"

    def tmux(*a):
        return subprocess.run(["tmux", *a], capture_output=True, text=True, check=True).stdout

    def screen():
        return tmux("capture-pane", "-t", name, "-p")

    def show(title):
        print(f"== {seconds} s: {title} ({time.strftime('%H:%M:%S')})")
        print("\n".join(l.rstrip() for l in screen().splitlines() if l.strip()), flush=True)

    def record():
        for f in sorted(home.rglob("videos/*.json")):
            return json.loads(f.read_text())
        return {}

    env = {**os.environ, "HOME": str(home), "TERM": "xterm-256color", "LANG": "C.UTF-8"}
    subprocess.run(["tmux", "new-session", "-d", "-s", name, "-x", "130", "-y", "42", "-c", str(work),
                    " ".join([binary, "--model", model, *extra])], env=env, check=True)
    try:
        time.sleep(5)
        unit = "seconds" if seconds > 1 else "second"
        tmux("send-keys", "-t", name, "-l",
             f"Make a {WORDS[seconds]} {unit} video ({seconds} s) of a barn owl on a mossy branch at dusk, blinking.")
        time.sleep(0.6)
        tmux("send-keys", "-t", name, "Enter")
        end = time.time() + 120
        while "Allow Video" not in screen():
            if time.time() > end:
                show("no question")
                return "stop", "the Video question never came; nothing was made"
            time.sleep(0.5)
        time.sleep(1)
        show("the question")
        text = screen()
        card = text[text.index("Allow Video"):]
        credits = [int(n.replace(",", "")) for n in re.findall(r"([\d,]+) credits", card)]
        if not credits or max(credits) > seconds * PER_SECOND or not re.search(rf"Length +{seconds} s", card):
            tmux("send-keys", "-t", name, "Escape")
            return "stop", f"the card does not say {seconds} s and at most {seconds * PER_SECOND} credits ({credits}); nothing was made"
        tmux("send-keys", "-t", name, "1")
        print("== approved once", flush=True)
        started, last = time.time(), ""
        while time.time() - started < 300:
            now = screen()
            if "Allow Video" in now and time.time() - started > 5:
                tmux("send-keys", "-t", name, "Escape")
                print("== refused a second call")
            quiet = re.sub(r"[\d.]+m? ?\d*s", "", now)
            if quiet != last:
                last = quiet
                show(f"{time.time() - started:.0f}s after the yes")
            state = record().get("state")
            files = sorted(home.rglob("videos/*.mp4"))
            if files:
                time.sleep(20)
                show("after the file arrived")
                print("record", json.dumps({k: v for k, v in record().items() if "url" not in k.lower()}))
                return "file", files[0]
            if state == "failed":
                time.sleep(12)
                show("failed")
                print("record", json.dumps(record()))
                flat = " ".join(screen().split())
                if "insufficient credits" in flat.lower() or "quota or credit" in flat.lower():
                    have = re.search(r"only (\d+)|(\d+) (?:are |credits )?available|available:? (\d+)", flat)
                    return "refused", int(next(g for g in have.groups() if g)) if have else None
                return "stop", "the video failed for another reason; not trying again"
            time.sleep(2)
        show("still waiting")
        print("record", json.dumps(record()))
        return "stop", "no file after 5 minutes; it may be charged, so not trying again"
    finally:
        subprocess.run(["tmux", "kill-session", "-t", name], capture_output=True)


result, detail = attempt(2)
if result == "refused":
    print(f"== 2 s refused for lack of credits; available: {detail}", flush=True)
    if detail is None or detail >= PER_SECOND:
        result, detail = attempt(1)
if result != "file":
    sys.exit(f"{result}: {detail}")
probe = ["ffprobe", "-v", "error", "-show_entries", "stream=codec_name,width,height,avg_frame_rate,nb_frames:format=duration", "-of", "json", str(detail)]
print("size", detail.stat().st_size, subprocess.run(probe, capture_output=True, text=True).stdout)
print("-----BEGIN MP4")
print(base64.encodebytes(detail.read_bytes()).decode(), end="")
print("-----END MP4")
