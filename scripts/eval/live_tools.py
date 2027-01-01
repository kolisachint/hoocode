#!/usr/bin/env python3
"""Live checks of the built-in tools: the real binary against real pages and a real model.

The test suites use loopback pages, a fake browser and a scripted model. This is the other
half, run by hand or from `.github/workflows/live-tools.yml`:

    scripts/eval/live_tools.py pages    # real pages and a real Chrome, scripted model: no key
    scripts/eval/live_tools.py model    # a real model picks the tools: needs OPENCODE_API_KEY

`model` spends a few cents of the key's quota. Both turn the Image and Video tools off, so
neither can make media. The key is read from the environment by hoocode itself; this script
never prints it. Exit code 0 when every case passed.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from mock_provider import MockProvider, Route  # noqa: E402

REPO = HERE.parent.parent
MODEL = "opencode-go/muse-ember-1.1"
ENDPOINT = "https://opencode.ai/zen/go/v1/responses"
PAGE = "https://example.com/"
PAGE_TEXT = "Example Domain"
CODEWORD = "plover-4417"


@dataclass
class Case:
    name: str
    # What the real model is asked, and the calls the scripted one makes.
    prompt: str
    # Tools that must run without an error, in the main session.
    tools: list[str]
    calls: list[dict[str, Any]] = field(default_factory=list)
    # Text one of those tools' results must hold.
    result: str = ""
    # Text the model's answer must hold.
    answer: str = ""
    # A case that reports but does not fail the run: it depends on a third party's rate limits.
    advisory: bool = False


PAGES = [
    Case(
        "web_fetch",
        "go",
        ["WebFetch"],
        [{"name": "WebFetch", "arguments": {"url": PAGE}}],
        PAGE_TEXT,
    ),
    Case(
        "web_search",
        "go",
        ["WebSearch"],
        [{"name": "WebSearch", "arguments": {"query": "Rust programming language"}}],
        "rust",
        advisory=True,
    ),
    Case(
        "browser",
        "go",
        ["browser_open", "browser_snapshot", "browser_eval"],
        [
            {"name": "browser_open", "arguments": {"url": PAGE}},
            {"name": "browser_snapshot", "arguments": {}},
            {"name": "browser_eval", "arguments": {"js": "document.title"}},
        ],
        PAGE_TEXT,
    ),
]

MODEL_CASES = [
    Case(
        "shell_search",
        "Which file in this project holds the word 'codeword'? Search for it and answer with "
        "the codeword itself.",
        ["Shell"],
        answer=CODEWORD,
    ),
    Case(
        "web_fetch",
        f"Read {PAGE} with WebFetch and answer with the page's heading.",
        ["WebFetch"],
        result=PAGE_TEXT,
        answer=PAGE_TEXT,
    ),
    Case(
        "web_search",
        "Use WebSearch to find the official site of the Rust programming language. Answer "
        "with its address.",
        ["WebSearch"],
        answer="rust-lang.org",
        advisory=True,
    ),
    Case(
        "browser",
        f"Open {PAGE} in the browser, take a snapshot, click the link on the page, and answer "
        "with the address of the page that opens.",
        ["browser_open", "browser_snapshot", "browser_act"],
        answer="iana.org",
    ),
    Case(
        "subagent_web_fetch",
        f"Use the Agent tool with a general-purpose agent. Its task: read {PAGE} with WebFetch "
        "and report the page's heading. Do not read the page yourself. Answer with the heading.",
        ["Agent"],
        answer=PAGE_TEXT,
    ),
]


def write_home(root: Path, port: int | None) -> tuple[Path, Path]:
    config = root / "home" / ".hoocode"
    work = root / "work"
    config.mkdir(parents=True)
    (work / "notes").mkdir(parents=True)
    (work / "notes" / "birds.txt").write_text(f"codeword: {CODEWORD}\n", encoding="utf-8")
    (work / "readme.txt").write_text("nothing here\n", encoding="utf-8")
    settings = {
        "enableWeb": True,
        "enableBrowser": True,
        "enableImage": False,
        "enableVideo": False,
        "enableSubagent": True,
        "autoNameSessions": False,
    }
    (config / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
    # Running a page script always asks, and nobody can answer here.
    (config / "hoo-config.json").write_text(
        json.dumps({"modes": {"build": {"auto_allow": ["browser_eval"]}}}), encoding="utf-8"
    )
    if port is not None:
        model = {"id": "mock-model", "name": "Mock", "contextWindow": 128000, "maxTokens": 4096}
        provider = {
            "baseUrl": f"http://127.0.0.1:{port}/v1",
            "api": "openai-completions",
            "apiKey": "mock-key",
            "models": [model],
        }
        (config / "models.json").write_text(
            json.dumps({"providers": {"mock": provider}}), encoding="utf-8"
        )
    return root / "home", work


def text_of(content: Any) -> str:
    parts = content if isinstance(content, list) else []
    return "\n".join(p.get("text", "") for p in parts if p.get("type") == "text")


def run_case(binary: Path, case: Case, live: bool, timeout: int) -> tuple[list[str], list[str]]:
    """Returns (problems, the tools that ran)."""
    with tempfile.TemporaryDirectory(prefix="live-tools-") as tmp:
        root = Path(tmp)
        provider = None
        port = None
        if not live:
            turns = [{"tool_calls": [call]} for call in case.calls] + [{"text": "done"}]
            provider = MockProvider({"parent": Route("parent", turns)})
            port = provider.start()
        try:
            home, work = write_home(root, port)
            env = {**os.environ, "HOME": str(home)}
            if not live:
                env.pop("OPENCODE_API_KEY", None)
            argv = [str(binary), "--mode", "json", "--enable-subagents", "--model"]
            argv.append(MODEL if live else "mock/mock-model")
            if not live:
                argv.append("--offline")
            argv += ["-p", case.prompt]
            try:
                done = subprocess.run(
                    argv,
                    cwd=work,
                    env=env,
                    # hoocode reads a piped stdin to its end.
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    text=True,
                    timeout=timeout,
                )
            except subprocess.TimeoutExpired:
                return [f"no answer in {timeout}s"], []
        finally:
            if provider is not None:
                provider.stop()

    good: list[str] = []
    ran: list[str] = []
    results: list[str] = []
    errors: list[str] = []
    answer = ""
    for line in done.stdout.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("type") == "tool_execution_end":
            name = event.get("toolName", "?")
            ran.append(name)
            text = text_of((event.get("result") or {}).get("content"))
            if event.get("isError"):
                errors.append(f"{name}: {text[:200]}")
            else:
                good.append(name)
                results.append(text)
        elif event.get("type") == "message_end":
            message = event.get("message") or {}
            if message.get("role") == "assistant":
                answer = text_of(message.get("content")) or answer
                if message.get("errorMessage"):
                    errors.append(f"model: {message['errorMessage'][:200]}")

    problems = [f"{name} did not run cleanly" for name in case.tools if name not in good]
    if case.result and case.result.lower() not in "\n".join(results).lower():
        problems.append(f"no result holds {case.result!r}")
    if case.answer and case.answer.lower() not in answer.lower():
        problems.append(f"the answer does not hold {case.answer!r}: {answer[:200]!r}")
    if problems:
        problems += errors
        if done.returncode != 0:
            problems.append(f"exit {done.returncode}: {done.stderr.strip()[-300:]}")
    return problems, ran


def check_key(key: str) -> str | None:
    """Asks the model one word without hoocode, so a bad key reads as a bad key. Returns what is
    wrong, never any part of the key."""
    hints = []
    if key != key.strip():
        hints.append("it has a space or a line break around it")
    if key.strip()[:1] in "\"'" or "=" in key:
        hints.append("it holds quotes or NAME=, not only the key")
    if len(key.strip()) < 20:
        hints.append("it is very short")
    body = {"model": MODEL.split("/")[1], "input": "Say ok.", "max_output_tokens": 64}
    headers = {
        "authorization": f"Bearer {key.strip()}",
        "content-type": "application/json",
        "user-agent": "hoocode",
        # Go answers 400 without one.
        "x-opencode-session": str(uuid.uuid4()),
    }
    request = urllib.request.Request(ENDPOINT, json.dumps(body).encode(), headers)
    try:
        with urllib.request.urlopen(request, timeout=60):
            return f"the saved key works, but {' and '.join(hints)}" if hints else None
    except urllib.error.HTTPError as err:
        said = err.read(300).decode("utf-8", "replace")
        hint = f"; {' and '.join(hints)}" if hints else ""
        return f"OpenCode Go answered {err.code} to the saved key{hint}: {said}"
    except OSError as err:
        return f"cannot reach OpenCode Go: {err}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("part", choices=["pages", "model"])
    parser.add_argument("--bin", type=Path, default=REPO / "target/debug/hoocode")
    parser.add_argument("--only", help="run the case with this name")
    parser.add_argument("--timeout", type=int, default=240, help="seconds per case")
    args = parser.parse_args()
    if not args.bin.exists():
        print(f"error: no binary at {args.bin}", file=sys.stderr)
        return 2
    live = args.part == "model"
    if live and not os.environ.get("OPENCODE_API_KEY"):
        print("error: OPENCODE_API_KEY is not set", file=sys.stderr)
        return 2
    if live and (problem := check_key(os.environ["OPENCODE_API_KEY"])):
        print(f"error: {problem}", file=sys.stderr)
        return 1
    cases = [c for c in (MODEL_CASES if live else PAGES) if args.only in (None, c.name)]
    if not cases:
        print(f"error: no case named {args.only}", file=sys.stderr)
        return 2
    failed = 0
    for case in cases:
        problems, ran = run_case(args.bin, case, live, args.timeout)
        state = "pass" if not problems else ("warn" if case.advisory else "FAIL")
        failed += state == "FAIL"
        print(f" {state}  {case.name:22} {', '.join(ran) or 'no tool ran'}", flush=True)
        for problem in problems:
            print(f"       {problem}", flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
