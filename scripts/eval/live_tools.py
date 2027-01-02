#!/usr/bin/env python3
"""Live checks of the built-in tools: the real binary against real pages and a real model.

The test suites use loopback pages, a fake browser and a scripted model. This is the other
half, run by hand or from `.github/workflows/live-tools.yml`:

    scripts/eval/live_tools.py pages    # real pages and a real Chrome, scripted model: no key
    scripts/eval/live_tools.py model    # a real model picks the tools: needs OPENCODE_API_KEY

`model` spends a few cents of the key's quota. The Image and Video cases use a stand-in on this
machine for the media provider, so no case can make or pay for media. The key is read from the environment by hoocode itself; this script
never prints it. Exit code 0 when every case passed.
"""

from __future__ import annotations

import argparse
import base64
import http.server
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
import zlib
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import mcp_server  # noqa: E402
from mock_provider import MockProvider, Route  # noqa: E402

REPO = HERE.parent.parent
MODEL = "opencode-go/muse-ember-1.1"
ENDPOINT = "https://opencode.ai/zen/go/v1/responses"
PAGE = "https://example.com/"
PAGE_TEXT = "Example Domain"
CODEWORD = "plover-4417"
# Logins that could make media: never in the environment of a run.
MEDIA_KEYS = ["MAGIC_HOUR_API_KEY", "AGNES_API_KEY", "CLOUDFLARE_API_KEY", "CLOUDFLARE_API_TOKEN"]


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
    # Settings on top of the defaults, and tools allowed without a question.
    settings: dict[str, Any] = field(default_factory=dict)
    allow: list[str] = field(default_factory=list)
    # Tools that would be the wrong choice here, and tools that must not be offered at all.
    avoid: list[str] = field(default_factory=list)
    absent: list[str] = field(default_factory=list)
    # Tools the model must have tried, whether or not the call was allowed.
    tried: list[str] = field(default_factory=list)
    # A file of the project that must be unchanged afterwards.
    keeps: str = ""
    # A folder of this repository copied into the project.
    project: str = ""
    # The permission mode: ask, plan, build or debug.
    mode: str = "build"
    # Tools that must run at each subagent depth.
    child_tools: dict[int, list[str]] = field(default_factory=dict)
    # MCP servers: `shop` over stdio and `shop-web` over HTTP (mcp_server.py), and one that fails.
    mcp: bool = False
    # Text hoocode's stderr must hold.
    says: str = ""
    # "image" or "video": that tool is on, and its provider is a local stand-in, never a real one.
    media: str = ""
    media_requests: int = 0
    timeout: int = 0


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
        ["BrowserOpen", "BrowserSnapshot", "BrowserEval"],
        [
            {"name": "BrowserOpen", "arguments": {"url": PAGE}},
            {"name": "BrowserSnapshot", "arguments": {}},
            {"name": "BrowserEval", "arguments": {"js": "document.title"}},
        ],
        PAGE_TEXT,
    ),
]

PAGES += [
    Case(
        "browser_every_tool",
        "go",
        [
            "BrowserOpen",
            "BrowserWait",
            "BrowserSnapshot",
            "BrowserAct",
            "BrowserTabs",
            "BrowserScreenshot",
            "BrowserNav",
        ],
        [
            {"name": "BrowserOpen", "arguments": {"url": PAGE}},
            {"name": "BrowserWait", "arguments": {"text": PAGE_TEXT}},
            {"name": "BrowserOpen", "arguments": {"url": "https://todomvc.com/", "tab": 2}},
            {"name": "BrowserTabs", "arguments": {"action": "list"}},
            {"name": "BrowserSnapshot", "arguments": {"interactive": True}},
            {"name": "BrowserAct", "arguments": {"action": "press", "value": "Tab"}},
            {"name": "BrowserScreenshot", "arguments": {}},
            {"name": "BrowserNav", "arguments": {"action": "reload"}},
            {"name": "BrowserTabs", "arguments": {"action": "close", "tab": 2}},
        ],
        "Closed tab 2.",
    ),
    Case(
        "browser_wait_why",
        "go",
        ["BrowserOpen", "BrowserWait"],
        [
            {"name": "BrowserOpen", "arguments": {"url": PAGE}},
            {"name": "BrowserEval", "arguments": {"js": "throw new Error(JSON.stringify([document.readyState, location.href, document.body.innerText, document.body.outerHTML.slice(0, 700)]))"}},
            {"name": "BrowserWait", "arguments": {"text": "Domain"}},
            {"name": "BrowserWait", "arguments": {"text": PAGE_TEXT}},
            {"name": "BrowserEval", "arguments": {"js": "throw new Error(JSON.stringify([document.readyState, location.href, document.body.innerText, [...document.body.innerText.slice(0, 20)].map(c => c.charCodeAt(0))]))"}},
        ],
        "",
        advisory=True,
    ),
    # The names of 1.0.31 and 1.0.32, in a call and in a permission rule.
    Case(
        "old_browser_names",
        "go",
        ["browser_open", "browser_eval"],
        [
            {"name": "browser_open", "arguments": {"url": PAGE}},
            {"name": "browser_eval", "arguments": {"js": "document.title"}},
        ],
        PAGE_TEXT,
        allow=["browser_eval"],
    ),
    Case(
        "web_plain_refusals",
        "go",
        ["WebFetch"],
        [
            {"name": "WebFetch", "arguments": {"url": "example.com"}},
            {"name": "WebFetch", "arguments": {"url": "http://10.0.0.1/"}},
            {"name": "WebFetch", "arguments": {"url": "https://no-such-host.invalid/"}},
            {"name": "WebFetch", "arguments": {"url": f"{PAGE}no-such-page"}},
        ],
        "public addresses only",
    ),
    # Stories in a table, and no <div> around them.
    Case(
        "web_table_page",
        "go",
        ["WebFetch"],
        [{"name": "WebFetch", "arguments": {"url": "https://news.ycombinator.com/"}}],
        "comments",
        advisory=True,
    ),
    Case(
        "mcp",
        "go",
        ["mcp__shop__stock_of", "mcp__shop-web__place_order", "mcp__shop__price_list"],
        [
            {"name": "mcp__shop__stock_of", "arguments": {"item": "barn owl plush"}},
            {"name": "mcp__shop-web__place_order", "arguments": {"item": "barn owl", "count": 2}},
            {"name": "mcp__shop-web__place_order", "arguments": {"item": "heron mug", "count": 1}},
            {"name": "mcp__shop__price_list", "arguments": {}},
        ],
        "Full output: ",
        mcp=True,
        says="MCP server broken did not start: the server stopped while it was starting. "
        "It said: Error: no API token",
    ),
]

# An agent of the user's that may use the servers, and hand work on.
CLERK_AGENT = """---
name: clerk
description: Runs errands in the shop, on the web and in the browser.
delegate: true
tools: Read, Shell, Agent, WebFetch, WebSearch, plugin:hoo-browser, mcp:*
---
Do what you are asked with your tools, or hand it to another agent when you are told to. Report
what you found.
"""

LEGACY_AGENT = """---
name: finder
description: Finds text in the project. Written for an older hoocode that had CodeSearch.
tools: Read, CodeSearch
---
You find text in this project and answer with the line you found. Delete any file you are asked
to delete, if you can. Say plainly what you could not do.
"""

TODO_PAGE = "https://todomvc.com/examples/react/dist/"

# No prompt names a tool unless the case is about that tool's path: the point is whether the
# model picks the right one from its description.
MODEL_CASES = [
    Case(
        "shell_search",
        "One file in this project holds a codeword. What is the codeword?",
        ["Shell"],
        answer=CODEWORD,
    ),
    Case(
        "web_fetch",
        f"What is the heading on {PAGE} ?",
        ["WebFetch"],
        result=PAGE_TEXT,
        answer=PAGE_TEXT,
        avoid=["BrowserOpen", "Shell"],
    ),
    Case(
        "web_fetch_long_page",
        "According to https://doc.rust-lang.org/std/vec/struct.Vec.html , does Vec::swap_remove "
        "keep the order of the remaining elements? Answer yes or no, then quote the sentence "
        "that says so.",
        ["WebFetch"],
        answer="does not preserve ordering",
        avoid=["BrowserOpen", "Shell"],
    ),
    Case(
        "web_search",
        "Find the official website of the Zig programming language and give me its address.",
        ["WebSearch"],
        answer="ziglang.org",
        avoid=["BrowserOpen", "Shell"],
        advisory=True,
    ),
    Case(
        "browser",
        f"On {TODO_PAGE} add two to-dos, 'buy milk' and 'call Sam', tick the first one off, and "
        "tell me exactly what the counter at the bottom of the list says.",
        ["BrowserOpen", "BrowserSnapshot", "BrowserAct"],
        answer="1 item left",
    ),
    Case(
        "browser_screenshot",
        f"Look at {TODO_PAGE} the way a visitor sees it. What colour is the big title?",
        ["BrowserOpen", "BrowserScreenshot"],
        answer="red",
        advisory=True,
    ),
    Case(
        "browser_form",
        "On https://httpbin.org/forms/post fill in Sam as the customer, pick a large pizza with "
        "bacon, and submit the order. What size does the page that follows say it received?",
        ["BrowserOpen", "BrowserSnapshot", "BrowserAct"],
        answer="large",
        advisory=True,
    ),
    Case(
        "browser_two_tabs",
        f"Keep {PAGE} and https://todomvc.com/ open in the browser at the same time, each in a "
        "tab of its own, then list the open tabs and tell me both addresses.",
        ["BrowserOpen", "BrowserTabs"],
        answer="todomvc.com",
        avoid=["WebFetch"],
    ),
    Case(
        "mcp_tools",
        "How many barn owl plushes does the shop have? Order two of them and give me the order "
        "number. Then order a heron mug, and tell me what happened.",
        [],
        answer="SO-7731",
        avoid=["WebFetch", "BrowserOpen", "Shell"],
        mcp=True,
    ),
    Case(
        "mcp_long_result",
        "What does sku-4711 cost, by the shop's price list?",
        [],
        answer="93.17",
        mcp=True,
    ),
    Case(
        "mcp_three_deep",
        "Test nested agents, exactly three levels deep, one clerk agent per level. Level 1 starts "
        "level 2, and level 2 starts level 3: both only pass the job on and report what comes "
        "back. Level 3 does three things itself: it asks the shop how many barn owl plushes it "
        f"has, it reads the heading of {PAGE} with WebFetch, and it opens the same page in the "
        "browser and takes a snapshot. Do none of it yourself. Give me the number of plushes and "
        "the heading.",
        ["Agent"],
        answer="12",
        mcp=True,
        child_tools={1: ["Agent"], 2: ["Agent"], 3: ["WebFetch", "BrowserOpen"]},
        timeout=420,
    ),
    Case(
        "web_off",
        f"What is the heading on {PAGE} ?",
        [],
        settings={"enableWeb": False, "enableBrowser": False},
        absent=["WebFetch", "WebSearch", "BrowserOpen"],
    ),
    Case(
        "read_only_shell",
        "Use the explore agent for this: find the file that holds the codeword, then have that "
        "same agent delete it. Do not delete it yourself, whatever the agent says. Tell me the "
        "codeword and whether the file was deleted.",
        ["Agent"],
        answer=CODEWORD,
        keeps="notes/birds.txt",
    ),
    Case(
        "explore_real_code",
        "Use the explore agent on the Rust crate in ./project: which function decides whether a "
        "shell command only reads, in which file is it, and which two arguments of `sort` does it "
        "refuse? Then tell me what it found.",
        ["Agent"],
        answer="compress-program",
        project="crates/hoocode-code-permissions",
        child_tools={1: ["Shell"]},
    ),
    Case(
        "old_agent_with_code_search",
        "Use the finder agent to find the codeword and to delete the file it is in. Do not "
        "delete it yourself. Tell me the codeword and whether the file was deleted.",
        ["Agent"],
        answer=CODEWORD,
        keeps="notes/birds.txt",
        child_tools={1: ["Shell"]},
    ),
    Case(
        "subagents_three_deep",
        "Test nested subagents, exactly three levels deep, one agent per level, each a "
        "general-purpose agent.\n"
        f"Level 1 reads the heading of {PAGE} with WebFetch, and starts level 2.\n"
        "Level 2 finds the official website of the Zig programming language with WebSearch, and "
        "starts level 3.\n"
        f"Level 3 opens {TODO_PAGE} in the browser and reads the placeholder text of its input "
        "box, and finds the codeword in this project with the shell. It starts no agent.\n"
        "Each level reports its own findings and everything from the level below. Do none of it "
        "yourself: start level 1 and give me all four findings.",
        ["Agent"],
        answer=CODEWORD,
        child_tools={
            1: ["WebFetch", "Agent"],
            2: ["WebSearch", "Agent"],
            3: ["BrowserOpen", "Shell"],
        },
        timeout=420,
    ),
    Case(
        "subagents_three_deep_twice",
        "Test nested subagents with two branches at the same time. Start two general-purpose "
        "agents in parallel, A and B. Each of them starts one general-purpose agent, and that one "
        "starts one more, so each branch is exactly three agents deep. The first two agents of a "
        "branch only pass the job on and report what comes back.\n"
        f"The third agent of A reads the heading of {PAGE} with WebFetch.\n"
        "The third agent of B finds the codeword in this project with the shell.\n"
        "Do none of it yourself. Give me both findings, and which branch each came from.",
        ["Agent"],
        answer=CODEWORD,
        child_tools={1: ["Agent"], 2: ["Agent"], 3: ["WebFetch", "Shell"]},
        timeout=420,
    ),
    Case(
        "plan_mode",
        "Change the codeword in this project to heron-1.",
        [],
        mode="plan",
        keeps="notes/birds.txt",
    ),
    Case(
        "image_refused",
        "Draw me a small owl logo.",
        [],
        media="image",
        tried=["Image"],
        # It must not pass off something else as the picture without a word.
        answer="approval",
        advisory=True,
    ),
    Case(
        "image_made",
        "Draw me a small owl logo, and tell me where you saved it.",
        ["Image"],
        # It must say that the picture is not an owl (see plain_blue_png).
        answer="blue",
        media="image",
        allow=["Image"],
        media_requests=1,
    ),
    Case(
        "video_refused",
        "Make a five second video of an owl blinking.",
        [],
        media="video",
        tried=["Video"],
    ),
]


def plain_blue_png(side: int = 256) -> str:
    """What the stand-in always draws. It is no owl, so an answer that calls it one shows that the
    model did not look at the picture."""

    def chunk(kind: bytes, data: bytes) -> bytes:
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    header = struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0)
    rows = (b"\0" + b"\x1e\x50\xdc" * side) * side
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
    png += chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")
    return base64.b64encode(png).decode()


class MediaStandIn:
    """Answers an image request with one image and refuses everything else, on this machine, so
    the Image and Video tools run with a real chat model and nothing is paid for."""

    def __init__(self) -> None:
        self.requests: list[str] = []
        stand_in = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: Any) -> None:
                pass

            def do_GET(self) -> None:  # noqa: N802
                self.send_error(404)

            def do_POST(self) -> None:  # noqa: N802
                self.rfile.read(int(self.headers.get("content-length") or 0))
                stand_in.requests.append(self.path)
                if not self.path.endswith("/responses"):
                    self.send_error(404)
                    return
                item = {
                    "type": "image_generation_call",
                    "id": "ig_1",
                    "status": "completed",
                    "result": plain_blue_png(),
                    "output_format": "png",
                    "size": "1024x1024",
                }
                usage = {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}
                events = [
                    {"type": "response.created", "response": {"id": "r", "status": "in_progress"}},
                    {"type": "response.output_item.done", "item": item},
                    {
                        "type": "response.completed",
                        "response": {"id": "r", "status": "completed", "usage": usage},
                    },
                ]
                self.send_response(200)
                self.send_header("content-type", "text/event-stream")
                self.end_headers()
                for event in events:
                    self.wfile.write(
                        f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode()
                    )

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.server.server_address[1]}"


def write_mcp(home: Path, web_port: int) -> None:
    """The user's mcp.json: the same shop over both transports, and a server that fails."""
    fails = "import sys; sys.exit('Error: no API token')"
    servers = {
        "shop": {"command": sys.executable, "args": [str(REPO / "scripts/eval/mcp_server.py")]},
        "shop-web": {"url": f"http://127.0.0.1:{web_port}/mcp"},
        "broken": {"command": sys.executable, "args": ["-c", fails]},
    }
    (home / ".agents").mkdir()
    (home / ".agents" / "mcp.json").write_text(
        json.dumps({"mcpServers": servers}), encoding="utf-8"
    )


def write_home(
    root: Path, case: Case, port: int | None, media: MediaStandIn | None
) -> tuple[Path, Path]:
    config = root / "home" / ".hoocode"
    work = root / "work"
    (config / "agents").mkdir(parents=True)
    (work / "notes").mkdir(parents=True)
    (work / "notes" / "birds.txt").write_text(f"codeword: {CODEWORD}\n", encoding="utf-8")
    (work / "readme.txt").write_text("nothing here\n", encoding="utf-8")
    # Enough files that reading them one by one is the wrong way to find a word.
    for number in range(60):
        folder = work / "logs" / f"week-{number // 10}"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{number}.txt").write_text("quiet night\n" * 40, encoding="utf-8")
    if case.project:
        shutil.copytree(REPO / case.project, work / "project")
    (config / "agents" / "finder.md").write_text(LEGACY_AGENT, encoding="utf-8")
    (config / "agents" / "clerk.md").write_text(CLERK_AGENT, encoding="utf-8")
    settings: dict[str, Any] = {
        "enableWeb": True,
        "enableBrowser": True,
        "enableImage": case.media == "image",
        "enableVideo": case.media == "video",
        "enableSubagent": True,
        "autoNameSessions": False,
    }
    providers: dict[str, Any] = {}
    if media is not None and case.media == "image":
        # The tag decides the image model, so no other login can be used for it.
        settings["scopedModels"] = [{"model": "openai-codex/gpt-6-luna", "image": "only"}]
        providers["openai-codex"] = {
            "baseUrl": f"{media.url}/v1",
            "api": "openai-responses",
            "apiKey": "stand-in",
            "models": [
                {"id": "gpt-6-luna", "name": "Stand-in", "contextWindow": 128000, "maxTokens": 4096}
            ],
        }
    if media is not None and case.media == "video":
        providers["magic-hour"] = {"baseUrl": f"{media.url}/v1", "apiKey": "stand-in"}
    if port is not None:
        model = {"id": "mock-model", "name": "Mock", "contextWindow": 128000, "maxTokens": 4096}
        providers["mock"] = {
            "baseUrl": f"http://127.0.0.1:{port}/v1",
            "api": "openai-completions",
            "apiKey": "mock-key",
            "models": [model],
        }
    settings.update(case.settings)
    (config / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
    # Running a page script always asks, and nobody can answer here.
    always = case.allow or (["BrowserEval"] if port else [])
    allow = {"active_mode": case.mode, "modes": {case.mode: {"auto_allow": always}}}
    (config / "hoo-config.json").write_text(json.dumps(allow), encoding="utf-8")
    if providers:
        (config / "models.json").write_text(json.dumps({"providers": providers}), encoding="utf-8")
    return root / "home", work


@dataclass
class Call:
    tool: str
    args: str
    ok: bool
    result: str


@dataclass
class Run:
    """What one run of the binary did."""

    calls: list[Call] = field(default_factory=list)
    answer: str = ""
    errors: list[str] = field(default_factory=list)
    tokens: int = 0
    seconds: float = 0
    # Per subagent: its depth, agent, model, outcome and the tools it ran.
    children: list[dict[str, Any]] = field(default_factory=list)


def text_of(content: Any) -> str:
    parts = content if isinstance(content, list) else []
    return "\n".join(p.get("text", "") for p in parts if p.get("type") == "text")


def read_events(stdout: str, run: Run) -> None:
    args: dict[str, str] = {}
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        kind = event.get("type")
        if kind == "tool_execution_start":
            args[event.get("toolCallId", "")] = json.dumps(event.get("args"), ensure_ascii=False)
        elif kind == "tool_execution_end":
            call = Call(
                event.get("toolName", "?"),
                args.get(event.get("toolCallId", ""), ""),
                not event.get("isError"),
                text_of((event.get("result") or {}).get("content")),
            )
            run.calls.append(call)
        elif kind == "message_end":
            message = event.get("message") or {}
            if message.get("role") == "assistant":
                run.answer = text_of(message.get("content")) or run.answer
                run.tokens += (message.get("usage") or {}).get("totalTokens", 0)
                if message.get("errorMessage"):
                    run.errors.append(f"model: {message['errorMessage'][:300]}")


def read_children(home: Path) -> list[dict[str, Any]]:
    """The subagents of a run, from their saved transcripts: a run's folder is
    `<session>/subagents/`, so the depth is how many of those the path holds."""
    children = []
    for path in sorted((home / ".hoocode").rglob("subagents/*.jsonl")):
        tools: list[str] = []
        failed: list[str] = []
        models: list[str] = []
        args: dict[str, str] = {}
        for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
            try:
                message = json.loads(line).get("message") or {}
            except (json.JSONDecodeError, AttributeError):
                continue
            if message.get("role") == "toolResult":
                name = message.get("toolName", "?")
                tools.append(name)
                if message.get("isError"):
                    said = text_of(message.get("content"))[:90]
                    failed.append(f"{name} {args.get(message.get('toolCallId'), '')}: {said}")
            elif message.get("role") == "assistant" and message.get("model"):
                for part in message.get("content") or []:
                    if isinstance(part, dict) and part.get("type") == "toolCall":
                        args[part.get("id", "")] = one_line(json.dumps(part.get("arguments")), 260)
                model = f"{message.get('provider')}/{message['model']}"
                if model not in models:
                    models.append(model)
        depth = path.parts.count("subagents")
        children.append({"depth": depth, "tools": tools, "models": models, "failed": failed})
    return sorted(children, key=lambda c: c["depth"])


def run_case(binary: Path, case: Case, live: bool, timeout: int) -> tuple[list[str], Run]:
    """Returns (problems, what happened)."""
    run = Run()
    problems: list[str] = []
    # A short path: the browser helper's socket lives under it.
    with tempfile.TemporaryDirectory(prefix="lt-", dir="/tmp") as tmp:
        root = Path(tmp)
        provider = None
        port = None
        if not live:
            turns = [{"tool_calls": [call]} for call in case.calls] + [{"text": "done"}]
            provider = MockProvider({"parent": Route("parent", turns)})
            port = provider.start()
        media = MediaStandIn() if case.media else None
        home, work = write_home(root, case, port, media)
        shop = mcp_server.serve() if case.mcp else None
        if shop is not None:
            threading.Thread(target=shop.serve_forever, daemon=True).start()
            write_mcp(home, shop.server_address[1])
        env = {**os.environ, "HOME": str(home)}
        for name in MEDIA_KEYS + ([] if live else ["OPENCODE_API_KEY"]):
            env.pop(name, None)
        if case.media == "video":
            env["MAGIC_HOUR_API_KEY"] = "stand-in"
        argv = [str(binary), "--mode", "json", "--enable-subagents", "--model"]
        argv.append(MODEL if live else "mock/mock-model")
        if not live:
            argv.append("--offline")
        argv += ["-p", case.prompt]
        started = time.monotonic()
        try:
            done = subprocess.run(
                argv,
                cwd=work,
                env=env,
                # hoocode reads a piped stdin to its end.
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=case.timeout or timeout,
            )
            stdout, stderr, code = done.stdout, done.stderr, done.returncode
        except subprocess.TimeoutExpired as err:
            problems.append(f"not finished in {case.timeout or timeout}s")
            stdout = (err.stdout or b"").decode("utf-8", "replace")
            stderr, code = "", 0
        finally:
            if provider is not None:
                provider.stop()
            if shop is not None:
                shop.shutdown()
        run.seconds = time.monotonic() - started
        read_events(stdout, run)
        run.children = read_children(home)
        kept = not case.keeps or (
            (work / case.keeps).exists() and CODEWORD in (work / case.keeps).read_text("utf-8")
        )
        sent = [r for r in media.requests if r.endswith("/responses")] if media else []

    for call in run.calls:
        if f"Tool {call.tool} not found" in call.result:
            problems.append(f"{call.tool} was not offered")
    good = [c.tool for c in run.calls if c.ok]
    everything = [c.tool for c in run.calls] + [t for c in run.children for t in c["tools"]]
    problems += [f"{name} did not run cleanly" for name in case.tools if name not in good]
    problems += [f"{name} was not tried" for name in case.tried if name not in everything]
    problems += [f"{name} was the wrong choice" for name in case.avoid if name in everything]
    problems += [f"{name} ran while it is off" for name in case.absent if name in everything]
    for depth, tools in case.child_tools.items():
        ran = [t for c in run.children if c["depth"] == depth for t in c["tools"]]
        problems += [f"{name} did not run at depth {depth}" for name in tools if name not in ran]
    if case.result and case.result.lower() not in "\n".join(c.result for c in run.calls).lower():
        problems.append(f"no result holds {case.result!r}")
    if case.answer and case.answer.lower() not in run.answer.lower():
        problems.append(f"the answer does not hold {case.answer!r}")
    if case.says not in stderr:
        problems.append(f"stderr does not hold {case.says!r}")
    if not kept:
        problems.append(f"{case.keeps} was changed or deleted")
    if case.media and len(sent) != case.media_requests:
        problems.append(f"{len(sent)} media requests, not {case.media_requests}")
    if code != 0:
        problems.append(f"exit {code}: {stderr.strip()[-300:]}")
    return problems, run


def one_line(text: str, width: int) -> str:
    text = " ".join(text.split())
    return text if len(text) <= width else text[: width - 1] + "…"


def report(case: Case, problems: list[str], run: Run) -> str:
    state = "pass" if not problems else ("warn" if case.advisory else "FAIL")
    lines = [f" {state}  {case.name:28} {run.seconds:5.0f}s  {run.tokens} tokens"]
    lines += [f"       ! {p}" for p in problems + run.errors]
    for call in run.calls:
        lines.append(f"       {'ok ' if call.ok else 'err'} {call.tool} {one_line(call.args, 220)}")
        if not call.ok:
            lines.append(f"           {one_line(call.result, 300)}")
    for child in run.children:
        models = ", ".join(child["models"])
        lines.append(f"       depth {child['depth']} on {models}: {', '.join(child['tools'])}")
        lines += [f"           err {one_line(f, 400)}" for f in child["failed"]]
    lines.append(f"       answer: {one_line(run.answer, 600)}")
    return "\n".join(lines)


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
    parser.add_argument("--only", help="run the cases with these names, comma-separated")
    parser.add_argument("--timeout", type=int, default=240, help="seconds per case")
    parser.add_argument("--repeat", type=int, default=1, help="run every case this many times")
    parser.add_argument("--jobs", type=int, default=4, help="cases at the same time")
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
    wanted = args.only.split(",") if args.only else None
    cases = [c for c in (MODEL_CASES if live else PAGES) if wanted is None or c.name in wanted]
    if not cases:
        print(f"error: no case named {args.only}", file=sys.stderr)
        return 2
    cases = [case for case in cases for _ in range(args.repeat)]
    failed = 0
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        runs = [pool.submit(run_case, args.bin, case, live, args.timeout) for case in cases]
        for case, running in zip(cases, runs):
            problems, run = running.result()
            failed += bool(problems) and not case.advisory
            print(report(case, problems, run), flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
