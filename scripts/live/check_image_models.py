#!/usr/bin/env python3
"""Live check of the verified image models (`crates/hoocode-ai-models/data/image-models.json`).

The release check, run by hand. Each row is sent one small image request the way
hoocode sends it (the hosted `image_generation` tool of a chat model, or the REST endpoint of
an image-only model), and the result is read back:
the file type (by its first bytes), the real size (from the PNG or JPEG header), and the
time taken. A row passes when an image comes back, its type matches the row's `format`,
and, for rows with `sizes: true`, the size matches the requested one.

Usage (from the repo root):

    scripts/live/check_image_models.py                      # dry run: prints, sends nothing
    scripts/live/check_image_models.py --only opencode-go/grok-4.7
    scripts/live/check_image_models.py --spend              # really sends, 1 image per row
    scripts/live/check_image_models.py --edit --spend       # checks editing (rows with edit: true)

Rules:

- The default is a dry run. Nothing is sent and no image is made.
- `--spend` is the only way to send. Each row is one real image generation on the account
  in `~/.hoocode/auth.json`. The image-only rows also take `CLOUDFLARE_API_KEY` (with
  `CLOUDFLARE_ACCOUNT_ID` when the token lists several accounts) or `AGNES_API_KEY`
  from the environment when `auth.json` has none.
- The stored tokens are used as they are. The script never refreshes a token and never
  writes `auth.json`. A Codex token that has expired: open hoocode once (it refreshes the
  token), then run this again.
- No token is printed. The token goes to curl through a config on stdin, not on argv.
- Python 3 stdlib only. HTTP goes through `curl` (Python's own TLS store fails on the
  maintainer's Mac).

Exit codes: 0 all rows pass (or a dry run), 1 a row failed, 2 bad usage or missing setup.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import struct
import subprocess
import sys
import tempfile
import time
import uuid
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
IMAGE_MODELS = ROOT / "crates/hoocode-ai-models/data/image-models.json"
MODELS = ROOT / "crates/hoocode-ai-models/data/models.json"
AUTH = Path(os.path.expanduser("~/.hoocode/auth.json"))

APIS = ("openai-responses", "openai-codex-responses")
# Image-only APIs (`IMAGE_ONLY_APIS`) and the variable that can hold each key.
REST_APIS = {"cloudflare-workers-ai-images": "CLOUDFLARE_API_KEY", "agnes-images": "AGNES_API_KEY"}
CLOUDFLARE_SIZE = (1024, 1536)
GENERATE_PROMPT = "Generate an image: a plain red apple on white."
EDIT_PROMPT = "Edit this image: make the red circle blue, change nothing else."
INSTRUCTIONS = "Always call the image_generation tool."
REQUEST_SIZE = "1024x1536"
CURL_TIMEOUT_S = 240
CODEX_MIN_LEFT_MS = 60_000


class Setup(Exception):
    """A problem before any request: bad usage, missing auth, unknown row."""


# -----------------------------------------------------------------------------
# Rows and endpoints
# -----------------------------------------------------------------------------


def load_rows(only: list[str], edit: bool) -> list[dict]:
    models = {(m["provider"], m["id"]): m for m in json.loads(MODELS.read_text())}
    rows = json.loads(IMAGE_MODELS.read_text())
    for row in rows:
        model = models.get((row["provider"], row["id"]))
        if model is None or model["api"] not in (*APIS, *REST_APIS):
            raise Setup(f"{row['provider']}/{row['id']} is not an image-capable model in models.json")
        row["api"] = model["api"]
        row["baseUrl"] = model["baseUrl"]
    if only:
        wanted = set(only)
        known = {f"{r['provider']}/{r['id']}" for r in rows}
        missing = sorted(wanted - known)
        if missing:
            raise Setup("not in image-models.json: " + ", ".join(missing))
        rows = [r for r in rows if f"{r['provider']}/{r['id']}" in wanted]
    return rows


def endpoint(row: dict) -> str:
    """The URL hoocode posts to (`resolve_codex_url` for Codex, `{base}/responses` otherwise)."""
    base = row["baseUrl"].rstrip("/")
    if row["api"] == "cloudflare-workers-ai-images":
        return f"{base}/{row['id']}"
    if row["api"] == "agnes-images":
        return f"{base}/images/generations"
    if row["api"] == "openai-codex-responses":
        if base.endswith("/codex/responses"):
            return base
        if base.endswith("/codex"):
            return base + "/responses"
        return base + "/codex/responses"
    return base + "/responses"


def tool_params(row: dict) -> dict:
    """The `image_generation` tool fields. Size only where the row follows it; the
    `gpt-*` models get `quality: low` to keep the check cheap. Grok gets the default."""
    tool: dict = {}
    if row["sizes"]:
        tool["size"] = REQUEST_SIZE
    if row["id"].startswith("gpt-"):
        tool["quality"] = "low"
    return tool


def request_body(row: dict, edit_image: str | None) -> dict:
    prompt = EDIT_PROMPT if edit_image else GENERATE_PROMPT
    content: list[dict] = [{"type": "input_text", "text": prompt}]
    if edit_image:
        content.append({"type": "input_image", "image_url": "data:image/png;base64," + edit_image})
    tool_choice = {"type": "image_generation"} if row["forceTool"] else "auto"
    return {
        "model": row["id"],
        "store": False,
        "stream": True,
        "instructions": INSTRUCTIONS,
        "input": [{"role": "user", "content": content}],
        "tools": [{"type": "image_generation", **tool_params(row)}],
        "tool_choice": tool_choice,
    }


# -----------------------------------------------------------------------------
# Auth (stored tokens only)
# -----------------------------------------------------------------------------


def load_auth() -> dict:
    if not AUTH.exists():
        if any(os.environ.get(var) for var in REST_APIS.values()):
            return {}
        raise Setup(f"no {AUTH}: open hoocode and log in first")
    return json.loads(AUTH.read_text())


def auth_for(row: dict, auth: dict, now_ms: int) -> tuple[dict, str | None, str]:
    """Headers for the row, an error or None, and a status line for the dry run.
    Never returns a secret in the status line."""
    provider = row["provider"]
    if row["api"] in REST_APIS:
        variable = REST_APIS[row["api"]]
        key = (auth.get(provider) or {}).get("key") or os.environ.get(variable)
        if not key:
            return {}, f"no {provider} key in auth.json and {variable} is not set", "missing"
        if key.startswith("cfk_"):
            return {}, "a Cloudflare Global API key: use an API token", "unusable"
        return {"Authorization": "Bearer " + key, "user-agent": "hoocode"}, None, "key present"
    if provider == "openai-codex":
        entry = auth.get("openai-codex")
        if not entry or not entry.get("access"):
            return {}, "no openai-codex login in auth.json: open hoocode and log in", "missing"
        left_ms = int(entry.get("expires", 0)) - now_ms
        if left_ms < CODEX_MIN_LEFT_MS:
            return {}, (
                "the Codex token has expired: open hoocode once (it refreshes the token), "
                "then run this again"
            ), "expired"
        headers = {
            "Authorization": "Bearer " + entry["access"],
            "ChatGPT-Account-Id": entry.get("accountId", ""),
            "originator": "pi",
            "openai-beta": "responses=experimental",
        }
        return headers, None, f"token valid for {left_ms // 60000} min"
    if provider == "opencode-go":
        entry = auth.get("opencode-go")
        if not entry or not entry.get("key"):
            return {}, "no opencode-go key in auth.json: add the key in hoocode", "missing"
        headers = {
            "Authorization": "Bearer " + entry["key"],
            "x-opencode-session": str(uuid.uuid4()),
            "user-agent": "hoocode",
        }
        return headers, None, "key stored"
    return {}, f"no login rules for provider {provider}", "unknown"


def curl_quote(text: str) -> str:
    """A double-quoted curl config string (backslash and quote escaped)."""
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def redact(text: str, secrets: list[str]) -> str:
    for secret in secrets:
        if secret:
            text = text.replace(secret, "<redacted>")
    return text


# -----------------------------------------------------------------------------
# Reference image for --edit (stdlib PNG, a red circle on white)
# -----------------------------------------------------------------------------


def reference_png(size: int = 256) -> str:
    rows = []
    cx = cy = size / 2
    r2 = (size * 0.3) ** 2
    for y in range(size):
        line = bytearray([0])  # filter type: none
        for x in range(size):
            red = (x - cx) ** 2 + (y - cy) ** 2 <= r2
            line += b"\xd0\x20\x20" if red else b"\xff\xff\xff"
        rows.append(bytes(line))

    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
    png += chunk(b"IDAT", zlib.compress(b"".join(rows)))
    png += chunk(b"IEND", b"")
    return base64.b64encode(png).decode("ascii")


# -----------------------------------------------------------------------------
# Reading the result
# -----------------------------------------------------------------------------


def sniff_format(data: bytes) -> str:
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        return "png"
    if data[:3] == b"\xff\xd8\xff":
        return "jpeg"
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        return "webp"
    if data[:6] in (b"GIF87a", b"GIF89a"):
        return "gif"
    return "unknown"


SOF_MARKERS = set(range(0xC0, 0xD0)) - {0xC4, 0xC8, 0xCC}


def image_size(data: bytes, fmt: str) -> tuple[int, int] | None:
    """Width and height from the header: PNG IHDR, or the JPEG SOF segment."""
    if fmt == "png" and data[12:16] == b"IHDR":
        width, height = struct.unpack(">II", data[16:24])
        return width, height
    if fmt == "jpeg":
        i = 2
        while i + 9 <= len(data):
            if data[i] != 0xFF:
                return None
            marker = data[i + 1]
            if marker == 0xFF:
                i += 1
                continue
            if marker in SOF_MARKERS:
                height, width = struct.unpack(">HH", data[i + 5 : i + 9])
                return width, height
            if marker in (0xD8, 0x01) or 0xD0 <= marker <= 0xD7:
                i += 2
                continue
            (length,) = struct.unpack(">H", data[i + 2 : i + 4])
            i += 2 + length
    return None


def read_stream(path: Path) -> tuple[dict | None, list[str], str | None]:
    """The image item (or None), the item types seen, and an error event's text."""
    image = None
    types: list[str] = []
    error = None
    for line in path.read_text(errors="replace").splitlines():
        if not line.startswith("data: "):
            continue
        try:
            event = json.loads(line[6:])
        except ValueError:
            continue
        kind = event.get("type", "")
        if kind == "response.output_item.done":
            item_type = event.get("item", {}).get("type", "")
            types.append(item_type)
            if item_type == "image_generation_call" and event["item"].get("result"):
                image = event["item"]
        if kind in ("error", "response.failed"):
            error = json.dumps(event)[:300]
    return image, types, error


# -----------------------------------------------------------------------------
# One request
# -----------------------------------------------------------------------------


def curl(args: list[str], headers: dict) -> tuple[int, str, bytes]:
    """curl with the headers on stdin. Returns (exit code, HTTP status, body)."""
    config = "".join("header = " + curl_quote(f"{k}: {v}") + "\n" for k, v in headers.items())
    with tempfile.TemporaryDirectory(prefix="check-image-") as tmp:
        out = Path(tmp) / "out"
        cmd = ["curl", "-s", "-m", str(CURL_TIMEOUT_S), "-o", str(out),
               "-w", "%{http_code}", *args, "--config", "-"]
        proc = subprocess.run(cmd, input=config, capture_output=True, text=True,
                              timeout=CURL_TIMEOUT_S + 30)
        return proc.returncode, proc.stdout.strip(), out.read_bytes() if out.exists() else b""


def cloudflare_url(row: dict, headers: dict) -> str | None:
    """The endpoint with the account id filled in, as hoocode does it."""
    account = os.environ.get("CLOUDFLARE_ACCOUNT_ID")
    if not account:
        root = row["baseUrl"].split("/accounts/")[0]
        _, status, body = curl([root + "/accounts"], headers)
        accounts = json.loads(body).get("result") or [] if status == "200" else []
        if len(accounts) != 1:
            return None
        account = accounts[0]["id"]
    return endpoint(row).replace("{CLOUDFLARE_ACCOUNT_ID}", account)


def send_rest(row: dict, headers: dict, edit_image: str | None, secrets: list[str]) -> dict:
    """One create or edit on an image-only endpoint."""
    prompt = EDIT_PROMPT if edit_image else GENERATE_PROMPT
    with tempfile.TemporaryDirectory(prefix="check-image-") as tmp:
        if row["api"] == "cloudflare-workers-ai-images":
            url = cloudflare_url(row, headers)
            if url is None:
                return {"ok": False, "seconds": 0.0, "reason": "set CLOUDFLARE_ACCOUNT_ID"}
            args = ["--form-string", f"prompt={prompt}"]
            if row["sizes"]:
                width, height = CLOUDFLARE_SIZE
                args += ["-F", f"width={width}", "-F", f"height={height}"]
            if edit_image:
                source = Path(tmp) / "input.png"
                source.write_bytes(base64.b64decode(edit_image))
                args += ["-F", f"input_image_0=@{source};type=image/png"]
        else:
            url = endpoint(row)
            extra: dict = {"response_format": "b64_json"}
            body = {"model": row["id"], "prompt": prompt, "size": "1K", "extra_body": extra}
            if row["sizes"]:
                body["ratio"] = "2:3"
            if edit_image:
                extra["image"] = ["data:image/png;base64," + edit_image]
            else:
                body["return_base64"] = True
            path = Path(tmp) / "body.json"
            path.write_text(json.dumps(body))
            headers = {**headers, "Content-Type": "application/json"}
            args = ["--data-binary", f"@{path}"]
        started = time.monotonic()
        code, status, reply = curl(["-X", "POST", url, *args], headers)
        seconds = time.monotonic() - started
    if code != 0 or status != "200":
        detail = redact(reply.decode(errors="replace")[:300].replace("\n", " "), secrets)
        return {"ok": False, "seconds": seconds, "reason": f"curl exit {code}, HTTP {status}: {detail}"}
    data = json.loads(reply)
    if row["api"] == "cloudflare-workers-ai-images":
        image = (data.get("result") or {}).get("image")
    else:
        image = (data.get("data") or [{}])[0].get("b64_json")
    if not image:
        return {"ok": False, "seconds": seconds, "reason": "no b64 image in the reply"}
    return {"ok": True, "seconds": seconds, "image": {"result": image}}


def expected_size(row: dict) -> str:
    """The size a row that follows sizes returns for the check's 2:3 request."""
    return {"agnes-images": "832x1248", "cloudflare-workers-ai-images": "1024x1536"}.get(
        row["api"], REQUEST_SIZE
    )


def send(row: dict, headers: dict, body: dict, secrets: list[str]) -> dict:
    """POST one request with curl. Returns the outcome; never prints a secret."""
    url = endpoint(row)
    config = "".join(
        "header = " + curl_quote(f"{name}: {value}") + "\n"
        for name, value in [("Content-Type", "application/json"), *headers.items()]
    )
    with tempfile.TemporaryDirectory(prefix="check-image-") as tmp:
        body_path = Path(tmp) / "body.json"
        out_path = Path(tmp) / "out.txt"
        body_path.write_text(json.dumps(body))
        cmd = [
            "curl", "-s", "-m", str(CURL_TIMEOUT_S),
            "-o", str(out_path), "-w", "%{http_code}",
            "-X", "POST", url,
            "--data-binary", f"@{body_path}",
            "--config", "-",
        ]
        started = time.monotonic()
        proc = subprocess.run(cmd, input=config, capture_output=True, text=True, timeout=CURL_TIMEOUT_S + 30)
        seconds = time.monotonic() - started
        if proc.returncode != 0:
            detail = redact(proc.stderr.strip().splitlines()[-1] if proc.stderr.strip() else "", secrets)
            return {"ok": False, "seconds": seconds, "reason": f"curl exit {proc.returncode}: {detail}"}
        status = proc.stdout.strip()
        text = out_path.read_text(errors="replace") if out_path.exists() else ""
        if status != "200":
            return {
                "ok": False, "seconds": seconds,
                "reason": f"HTTP {status}: " + redact(text[:300].replace("\n", " "), secrets),
            }
        image, types, error = read_stream(out_path)
        if image is None:
            reason = "no image in the stream"
            if error:
                reason += ": " + redact(error, secrets)
            else:
                reason += f" (item types: {', '.join(types) or 'none'})"
            return {"ok": False, "seconds": seconds, "reason": reason}
        return {"ok": True, "seconds": seconds, "image": image}


def judge(row: dict, outcome: dict) -> dict:
    """Turn a raw outcome into the row's result: format, real size, pass or fail."""
    result = {"ok": False, "seconds": outcome["seconds"], "format": "-", "size": "-", "reason": outcome.get("reason", "")}
    if not outcome["ok"]:
        return result
    data = base64.b64decode(outcome["image"]["result"])
    fmt = sniff_format(data)
    result["format"] = fmt
    size = image_size(data, fmt)
    if size is None:
        result["reason"] = f"could not read the size of a {fmt} image"
        return result
    result["size"] = f"{size[0]}x{size[1]}"
    if fmt not in ("png", "jpeg"):
        result["reason"] = f"returned {fmt}, want png or jpeg"
    elif fmt != row["format"]:
        result["reason"] = f"returned {fmt}, the row says {row['format']}"
    elif row["sizes"] and result["size"] != expected_size(row):
        result["reason"] = f"asked {expected_size(row)}, got {result['size']}"
    else:
        result["ok"] = True
    return result


# -----------------------------------------------------------------------------
# Main
# -----------------------------------------------------------------------------


def name(row: dict) -> str:
    return f"{row['provider']}/{row['id']}"


def dry_run(rows: list[dict], auth: dict, edit: bool) -> int:
    now_ms = int(time.time() * 1000)
    print(f"DRY RUN: nothing is sent. Mode: {'edit' if edit else 'generate'}.")
    for row in rows:
        if edit and not row["edit"]:
            print(f"- {name(row)}: skipped (edit false)")
            continue
        headers, error, status = auth_for(row, auth, now_ms)
        print(f"- {name(row)}")
        print(f"    POST {endpoint(row)}")
        if row["api"] in REST_APIS:
            print(f"    REST image endpoint; expects {row['format']}")
        else:
            print(f"    tool: {json.dumps({'type': 'image_generation', **tool_params(row)})}")
            print(f"    tool_choice: {'forced' if row['forceTool'] else 'auto'}; expects {row['format']}")
        print(f"    headers: {', '.join(headers) or '(none)'}")
        print(f"    auth: {status}" + (f" ({error})" if error else ""))
    count = sum(1 for r in rows if not edit or r["edit"])
    print(f"\nWould send {count} request(s), {count} image generation(s). Nothing was sent.")
    print("Run with --spend to send.")
    return 0


def spend(rows: list[dict], auth: dict, edit: bool) -> int:
    edit_image = reference_png() if edit else None
    failed = 0
    print(f"{'mode':<8} {'row':<34} {'result':<6} {'format':<7} {'size':<11} {'time':>6}  note")
    for row in rows:
        if edit and not row["edit"]:
            continue
        now_ms = int(time.time() * 1000)
        headers, error, _status = auth_for(row, auth, now_ms)
        secrets = [headers[k].removeprefix("Bearer ") for k in ("Authorization",) if k in headers]
        if error:
            outcome = {"ok": False, "seconds": 0.0, "reason": error}
        elif row["api"] in REST_APIS:
            outcome = send_rest(row, headers, edit_image, secrets)
        else:
            body = request_body(row, edit_image)
            outcome = send(row, headers, body, secrets)
        result = judge(row, outcome)
        verdict = "PASS" if result["ok"] else "FAIL"
        if not result["ok"]:
            failed += 1
        note = "" if result["ok"] else result["reason"]
        print(
            f"{'edit' if edit else 'gen':<8} {name(row):<34} {verdict:<6} {result['format']:<7} "
            f"{result['size']:<11} {result['seconds']:>5.1f}s  {note}"
        )
        sys.stdout.flush()
    total = sum(1 for r in rows if not edit or r["edit"])
    print(f"\n{total - failed} passed, {failed} failed.")
    return 1 if failed else 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--spend", action="store_true", help="really send (default: dry run)")
    parser.add_argument("--only", action="append", default=[], metavar="PROVIDER/ID",
                        help="check only this row (repeatable)")
    parser.add_argument("--edit", action="store_true", help="check editing: send a reference image")
    args = parser.parse_args(argv)
    try:
        rows = load_rows(args.only, args.edit)
        auth = load_auth()
    except Setup as err:
        print(f"error: {err}", file=sys.stderr)
        return 2
    if not rows:
        print("error: no rows to check", file=sys.stderr)
        return 2
    if args.spend:
        return spend(rows, auth, args.edit)
    return dry_run(rows, auth, args.edit)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
