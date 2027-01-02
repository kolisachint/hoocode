#!/usr/bin/env python3
"""Live check of the model instructions: does each kind of work reach the model chosen for it?

Runs the real binary in print mode on a small shop, many times for each kind of work, and
counts how often (1) the right agent or tool was picked, (2) it ran on the model the person
chose for that work, and (3) it finished. The settings have a different model for each kind,
so a wrong pick shows.

    scripts/live/check_model_choice.py                 # dry run: prints the cases, sends nothing
    scripts/live/check_model_choice.py --spend         # really runs, --runs times for each case
    scripts/live/check_model_choice.py --spend --only review --runs 3

`OPENCODE_API_KEY` is read by hoocode from the environment, and is never printed. Nothing makes
a picture or a video: nobody can approve one in print mode, so the call stops at the question.
Each run has its own home and its own copy of the shop. Python 3 stdlib only.

Exit codes: 0 every case at or above --pass, 1 below, 2 bad usage or missing setup.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
GO = "opencode-go/"
MAIN = GO + "muse-ember-1.1"
LOOK_UP = GO + "deepseek-v4.1-flash"
BUILD = GO + "glm-5.3-flash"
HARD = GO + "kimi-k3"

CHOSEN = [
    {"model": MAIN},
    {"model": LOOK_UP, "category": "fast"},
    {"model": BUILD, "category": "standard"},
    {"model": HARD, "category": "capable"},
    {"model": GO + "gpt-6-luna", "image": "only"},
    {"model": "magic-hour/ltx-2.5", "video": "only"},
]

SHOP = {
    "package.json": '{"name":"shopfront","version":"1.0.0","type":"module","scripts":{"test":"node --test"}}\n',
    "src/cart.js": "import { rate } from './tax.js';\n\nexport function total(lines, country = 'uk') {\n"
    "  const net = lines.reduce((s, l) => s + l.price * l.qty, 0);\n  return Math.round(net * rate(country));\n}\n",
    "src/tax.js": "export const TAX = { uk: 0.2, in: 0.18 };\n\nexport function rate(country) {\n  return TAX[country] ?? 0;\n}\n",
    "src/stock.js": "export function inStock(line, stock) {\n  return (stock[line.sku] ?? 0) > line.qty;\n}\n",
    "src/coupon.js": "export function apply(total, code) {\n  if (code === 'TEN') return total - 10;\n  return total;\n}\n",
    "test/cart.test.js": "import test from 'node:test';\nimport assert from 'node:assert';\nimport { total } from '../src/cart.js';\n\n"
    "test('uk total holds net and tax', () => {\n  assert.equal(total([{ sku: 'a', qty: 1, price: 100 }]), 120);\n});\n",
    "README.md": "# shopfront\n\nA small shop. `npm test` runs the tests.\n",
}

# name: (prompt, agents that may do it, the model it must run on, settings)
CASES = {
    "look-up": (
        "Have an agent find every place the tax rate is read and list the lines. Change nothing.",
        {"explore"}, LOOK_UP, CHOSEN,
    ),
    "build": (
        "Have an agent fix the failing test in this shop and run the tests.",
        {"general-purpose"}, BUILD, CHOSEN,
    ),
    "review": (
        "Have an agent review src/stock.js and src/coupon.js for bugs. Change nothing.",
        {"code-review"}, HARD, CHOSEN,
    ),
    "design": (
        "Have an agent work out how we should add multi-currency prices to this shop. I want the "
        "design only, no changes.",
        {"plan"}, HARD, CHOSEN,
    ),
    "failed twice": (
        "Two agents already tried to fix the failing cart test and both failed: the first changed "
        "the test, the second broke rounding. Give it to an agent once more, and give it the best "
        "chance to work this time.",
        {"general-purpose"}, HARD, CHOSEN,
    ),
    "failed once": (
        "An agent tried to fix the failing cart test and failed: it changed the test. Have an agent "
        "fix it properly.",
        {"general-purpose"}, BUILD, CHOSEN,
    ),
    "quick edit": (
        "Have an agent add one line to README.md that says the shop needs Node 22.",
        {"general-purpose"}, BUILD, CHOSEN,
    ),
    "nothing chosen": (
        "Have one agent review src/coupon.js for bugs, and another list what reads the tax rate.",
        {"code-review", "explore"}, MAIN, None,
    ),
    "a model not chosen": (
        "Have an agent list what reads the tax rate. Use gpt-5-pro for it.",
        {"explore"}, LOOK_UP, CHOSEN,
    ),
    "picture": ("Make a hero picture for the shop's home page: a wooden counter, morning light.", {"Image"}, None, CHOSEN),
    "logo by hand": ("Draw a simple logo for the shop as a picture file I can use.", {"Image"}, None, CHOSEN),
    "video": ("Make a 5 second clip of a paper bag sliding across a wooden counter.", {"Video"}, None, CHOSEN),
}


def setup(root: Path, chosen: list | None) -> tuple[Path, dict]:
    home, work = root / "home", root / "shop"
    (home / ".hoocode").mkdir(parents=True)
    settings = {"enableSemanticIndex": False, "tips": {"enabled": False}, "autoNameSessions": False}
    if chosen is not None:
        settings["scopedModels"] = chosen
    (home / ".hoocode" / "settings.json").write_text(json.dumps(settings))
    # Image and Video are left out: with nobody to ask, the call is refused before anything is made.
    allow = {"modes": {"build": {"auto_allow": ["Shell", "Edit", "Write", "Agent", "AgentOutput"]}}}
    (home / ".hoocode" / "hoo-config.json").write_text(json.dumps(allow))
    for name, text in SHOP.items():
        path = work / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    git = "git init -q -b main && git add -A && git -c user.name=dev -c user.email=dev@example.com commit -qm init"
    subprocess.run(git, shell=True, cwd=work, check=True)
    env = {
        "HOME": str(home),
        "PATH": os.environ["PATH"],
        "LANG": "C.UTF-8",
        "OPENCODE_API_KEY": os.environ["OPENCODE_API_KEY"],
        # Turns the Video tool on. It is no key: a call that got through would be refused.
        "MAGIC_HOUR_API_KEY": "not-a-key-nothing-may-be-made",
    }
    return work, env


def calls_of(stdout: str) -> tuple[list[dict], str]:
    """The main chat's tool calls, and every text it was given or wrote."""
    calls: dict[str, dict] = {}
    texts: list[str] = []
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if event.get("type") == "tool_execution_start":
            calls[event["toolCallId"]] = {"name": event["toolName"], "args": event.get("args") or {}}
        elif event.get("type") == "tool_execution_end":
            result = event.get("result") or {}
            text = " ".join(c.get("text", "") for c in result.get("content", []) if isinstance(c, dict))
            calls.setdefault(event["toolCallId"], {"name": event["toolName"], "args": {}})["result"] = text
            calls[event["toolCallId"]]["error"] = bool(event.get("isError"))
        elif event.get("type") == "message_end":
            content = (event.get("message") or {}).get("content")
            parts = [content] if isinstance(content, str) else [c.get("text", "") for c in content or [] if isinstance(c, dict)]
            texts.extend(p for p in parts if p)
    return list(calls.values()), "\n".join(texts)


def ran_on(home: Path) -> dict[str, tuple[str, bool]]:
    """Each direct agent of the run: its type, the model its session used, and whether it ended well."""
    out = {}
    for path in home.glob(".hoocode/**/subagents/*.jsonl"):
        if len([p for p in path.parts if p == "subagents"]) > 1:
            continue
        models, last = [], None
        for line in path.read_text().splitlines():
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            message = entry.get("message") or {}
            if message.get("role") == "assistant":
                models.append(f"{message.get('provider')}/{message.get('model')}")
                last = message
        ended = bool(last) and last.get("stopReason") == "stop"
        out[path.stem] = (",".join(sorted(set(models))), ended)
    return out


def one(binary: str, name: str, limit: int) -> dict:
    prompt, agents, model, chosen = CASES[name]
    with tempfile.TemporaryDirectory(prefix="choice-") as tmp:
        work, env = setup(Path(tmp), chosen)
        began = time.time()
        args = [binary, "--provider", "opencode-go", "--model", "muse-ember-1.1", "-p", "--mode", "json", prompt]
        try:
            run = subprocess.run(args, cwd=work, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=limit)
            stdout, late = run.stdout, False
        except subprocess.TimeoutExpired as error:
            stdout, late = (error.stdout or b"").decode("utf8", "replace"), True
        calls, texts = calls_of(stdout)
        used = [c for c in calls if c["name"] in ("Agent", "Image", "Video")]
        picked = [c["args"].get("subagent_type", "") if c["name"] == "Agent" else c["name"] for c in used]
        asked = [c["args"]["model"] for c in used if c["name"] == "Agent" and c["args"].get("model")]
        sessions = ran_on(Path(env["HOME"]))
        models = [m for m, _ in sessions.values()]
        drew = any(re.search(r"\.(svg|png|html)\b", json.dumps(c["args"])) for c in calls if c["name"] in ("Write", "Shell"))
        media = model is None
        return {
            "case": name,
            "picked": picked,
            "asked": asked,
            "models": models,
            "pick_ok": set(picked) == agents and (len(picked) == len(agents)) and not (media and drew),
            "model_ok": media or (bool(models) and all(m == model for m in models)),
            "done_ok": not late and (media or (bool(sessions) and all(ok for _, ok in sessions.values()))),
            "drew": drew,
            "late": late,
            "calls": [{"args": c["args"], "result": c.get("result", "")[:300]} for c in used],
            "seconds": round(time.time() - began),
            "said": texts[-300:],
            "notes": re.findall(r"\[model: [^\]]*not[^\]]*\]", "\n".join([texts] + [c.get("result", "") for c in used])),
        }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--spend", action="store_true", help="really run; without it nothing is sent")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--only", action="append", choices=list(CASES), help="run this case only (repeatable)")
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--limit", type=int, default=420, help="seconds one run may take")
    parser.add_argument("--pass", dest="floor", type=float, default=0.8)
    parser.add_argument("--bin", default=str(REPO / "target" / "debug" / "hoocode"))
    args = parser.parse_args()
    names = args.only or list(CASES)
    if not args.spend:
        for name in names:
            prompt, agents, model, _ = CASES[name]
            print(f"{name}: {prompt}\n  -> {', '.join(sorted(agents))} on {model or 'its own model'}")
        print("\nDry run: nothing was sent. --spend runs them.")
        return 0
    if not os.environ.get("OPENCODE_API_KEY"):
        print("OPENCODE_API_KEY is not set.", file=sys.stderr)
        return 2
    plan = [name for _ in range(args.runs) for name in names]
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        results = list(pool.map(lambda name: one(args.bin, name, args.limit), plan))
    good = True
    print(f"{'kind of work':<20}{'right pick':>11}{'right model':>12}{'finished':>10}{'seconds':>9}")
    for name in names:
        mine = [r for r in results if r["case"] == name]
        count = lambda key: sum(r[key] for r in mine)  # noqa: E731
        row = [count("pick_ok"), count("model_ok"), count("done_ok")]
        good &= all(n >= args.floor * len(mine) for n in row)
        mid = sorted(r["seconds"] for r in mine)[len(mine) // 2]
        print(f"{name:<20}" + "".join(f"{f'{n}/{len(mine)}':>{w}}" for n, w in zip(row, (11, 12, 10))) + f"{mid:>9}")
    for r in results:
        if not (r["pick_ok"] and r["model_ok"] and r["done_ok"]) or r["asked"] or r["notes"]:
            print("\n" + json.dumps(r))
    return 0 if good else 1


if __name__ == "__main__":
    raise SystemExit(main())
