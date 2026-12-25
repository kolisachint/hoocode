#!/usr/bin/env python3
"""Live check of the verified video models (`crates/hoocode-ai-models/data/video-models.json`).

A dry run by default: it prints what it would send and sends nothing. `--spend` first asks the
free estimate, then creates one video per chosen kind and spends credits. The key is read from
MAGIC_HOUR_API_KEY only. Each create is sent once and never repeated: if the reply is lost,
look in your Magic Hour library. There is no cancel.

    scripts/live/check_video_models.py                        # dry run
    scripts/live/check_video_models.py --spend                # text-to-video, 1 s, 16:9
    scripts/live/check_video_models.py --spend --image a.png  # image-to-video
    scripts/live/check_video_models.py --spend --text --image a.png --seconds 5 --ratio 9:16

Change `ratios` or `maxSeconds` in video-models.json only after the value passed here.
"""

import argparse
import json
import os
import pathlib
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

BASE = "https://api.magichour.ai/v1"
MODEL = "ltx-2.5"
RESOLUTION = "480p"
TYPES = {".png": ("png", "image/png"), ".jpg": ("jpg", "image/jpeg"),
         ".jpeg": ("jpg", "image/jpeg"), ".webp": ("webp", "image/webp")}


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


def fetch(url, method="GET", body=None, headers=None):
    """The reply's bytes. Errors name the status and the API's words, never a URL or a key."""
    request = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    try:
        with OPENER.open(request, timeout=120) as reply:
            return reply.read()
    except urllib.error.HTTPError as error:
        said = ""
        if url.startswith(BASE):
            said = error.read(300).decode("utf-8", "replace")
        raise SystemExit(f"HTTP {error.code} {said}".strip())
    except urllib.error.URLError as error:
        raise SystemExit(f"connection failed: {error.reason}")


def api(key, path, body=None, extra=None):
    headers = {"Authorization": f"Bearer {key}", "User-Agent": "hoocode-check"}
    headers.update(extra or {})
    data = None
    if body is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(body).encode()
    return json.loads(fetch(BASE + path, "POST" if body is not None else "GET", data, headers))


def check(key, kind, args):
    query = urllib.parse.urlencode({
        "tool": kind, "model": MODEL, "resolution": RESOLUTION,
        "end_seconds": args.seconds, "audio": "false",
    })
    body = {"name": "hoocode check", "model": MODEL, "resolution": RESOLUTION,
            "end_seconds": args.seconds, "audio": False, "style": {"prompt": args.prompt}}
    if kind == "text-to-video":
        body["aspect_ratio"] = args.ratio
    else:
        body["assets"] = {"image_file_path": "<uploaded path>"}
    print(f"{kind}: {json.dumps(body)}")
    if not args.spend:
        return
    print("estimate:", api(key, f"/estimate/video?{query}"))
    if kind == "image-to-video":
        source = pathlib.Path(args.image)
        extension, media_type = TYPES[source.suffix.lower()]
        item = api(key, "/files/upload-urls",
                   {"items": [{"type": "image", "extension": extension}]})["items"][0]
        # The signed URL gets the bytes without the key.
        fetch(item["upload_url"], "PUT", source.read_bytes(), {"Content-Type": media_type})
        body["assets"] = {"image_file_path": item["file_path"]}
    started = time.time()
    job = api(key, f"/{kind}", body, {"Idempotency-Key": f"hoocode-check-{uuid.uuid4()}"})
    print(f"job {job['id']}, charged {job.get('credits_charged')}")
    while time.time() - started < 600:
        time.sleep(5)
        project = api(key, f"/video-projects/{job['id']}")
        status = project.get("status")
        if status in ("queued", "rendering"):
            continue
        if status != "complete":
            raise SystemExit(f"job {job['id']}: {status} {project.get('error')}")
        data = fetch(project["downloads"][0]["url"])
        if data[4:8] != b"ftyp":
            raise SystemExit(f"job {job['id']}: the download is not an MP4")
        out = pathlib.Path(f"check-{kind}-{job['id']}.mp4")
        out.write_bytes(data)
        print(f"PASS {kind} in {time.time() - started:.0f} s: {project.get('width')}x"
              f"{project.get('height')}, {len(data)} bytes, charged "
              f"{project.get('credits_charged')}, saved {out}")
        return
    raise SystemExit(f"job {job['id']} still running after 10 minutes; it stays in your library")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--spend", action="store_true", help="really send; spends credits")
    parser.add_argument("--text", action="store_true", help="check text-to-video")
    parser.add_argument("--image", metavar="FILE", help="check image-to-video with this picture")
    parser.add_argument("--seconds", type=int, default=1)
    parser.add_argument("--ratio", choices=["16:9", "9:16", "1:1"], default="16:9")
    parser.add_argument("--prompt", default="a red paper boat drifting on a calm pond")
    args = parser.parse_args()
    if not 1 <= args.seconds <= 10:
        parser.error("--seconds must be 1 to 10")
    if args.image and pathlib.Path(args.image).suffix.lower() not in TYPES:
        parser.error("--image must be a PNG, JPEG or WebP file")
    if args.image and not pathlib.Path(args.image).is_file():
        parser.error("--image does not exist")
    key = os.environ.get("MAGIC_HOUR_API_KEY", "")
    if args.spend and not key:
        parser.error("set MAGIC_HOUR_API_KEY")
    kinds = []
    if args.text or not args.image:
        kinds.append("text-to-video")
    if args.image:
        kinds.append("image-to-video")
    if not args.spend:
        print("dry run: nothing is sent (use --spend)")
    for kind in kinds:
        check(key, kind, args)


if __name__ == "__main__":
    sys.exit(main())
