# SPDX-License-Identifier: AGPL-3.0-or-later
"""Render a local, declarative HTML/CSS shot to PNGs and a silent QuickTime clip."""
import argparse
import hashlib
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from urllib.parse import unquote, urlsplit

ORIGIN = "https://bobbycat.invalid"
TYPES = {
    ".png": "image/png", ".jpeg": "image/jpeg", ".jpg": "image/jpeg", ".webp": "image/webp",
    ".woff": "font/woff", ".woff2": "font/woff2", ".ttf": "font/ttf", ".otf": "font/otf",
}


def asset(root, name):
    url = urlsplit(name)
    relative = unquote(url.path)
    if (url.scheme or url.netloc or not relative or "\\" in relative or ":" in relative
            or relative.startswith("/") or ".." in Path(relative).parts):
        raise ValueError(f"Only relative local images and fonts are allowed: {name}")
    path = root
    for part in Path(relative).parts:
        path = path / part
        if path.is_symlink() or getattr(path.lstat(), "st_reparse_tag", 0):
            raise ValueError(f"Linked assets are not allowed: {name}")
    path = path.resolve(strict=True)
    if not path.is_relative_to(root) or not path.is_file() or path.suffix.lower() not in TYPES:
        raise ValueError(f"Unsupported or out-of-folder asset: {name}")
    return path


class StaticPage(HTMLParser):
    """Reject executable content before opening a browser, even if scripts are disabled."""
    tags = set(("html head body title meta style main header footer section article aside "
                "div span h1 h2 h3 h4 h5 h6 p br hr strong b em i small ol ul li figure "
                "figcaption img").split())

    def __init__(self, path):
        super().__init__()
        self.root = path.parent
        self.source = path.read_text(encoding="utf-8-sig")
        self.feed(self.source)
        self.close()
        if re.search(r"@import|(?:https?|file|data|javascript):|(?:src|url)\s*[(=]\s*['\"]?//",
                     self.source, re.I):
            raise ValueError("External resources and imports are not supported")
        for match in re.finditer(r"url\(\s*['\"]?([^'\"\)]+)['\"]?\s*\)", self.source, re.I):
            asset(self.root, match.group(1).strip())

    def handle_starttag(self, tag, attrs):
        if tag not in self.tags:
            raise ValueError(f"Unsupported element <{tag}>. Supply a static HTML/CSS shot.")
        for key, val in attrs:
            if tag == "img" and key == "src":
                asset(self.root, val or "")
            elif key not in {"class", "id", "style", "lang", "dir", "charset", "alt", "width",
                             "height", "name", "content", "role"} and not key.startswith(("data-", "aria-")):
                raise ValueError(f"Unsupported attribute: {key}")


def local_browser():
    for base in ("ProgramFiles(x86)", "ProgramFiles"):
        for binary in ("Microsoft/Edge/Application/msedge.exe", "Google/Chrome/Application/chrome.exe"):
            candidate = Path(os.environ.get(base, "/")) / binary
            if candidate.is_file():
                return str(candidate)
    return shutil.which("chromium") or shutil.which("google-chrome")


def render(source, output, width, height, fps, frames):
    shot = StaticPage(source)
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("An offline FFmpeg executable is required on PATH")
    from playwright.sync_api import sync_playwright

    output.mkdir(parents=True, exist_ok=False)
    sequence = output / "frames"
    sequence.mkdir()
    assets = {}
    blocked = []

    def serve(route):
        req = route.request
        if req.url == ORIGIN + "/index.html" and req.resource_type == "document":
            route.fulfill(content_type="text/html; charset=utf-8", body=shot.source,
                          headers={"Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'; "
                                   "img-src 'self'; font-src 'self'; base-uri 'none'; form-action 'none'"})
            return
        if req.url.startswith(ORIGIN + "/") and req.resource_type in {"image", "font"}:
            try:
                file = asset(shot.root, req.url[len(ORIGIN) + 1:])
                body = file.read_bytes()
                assets[file.relative_to(shot.root).as_posix()] = hashlib.sha256(body).hexdigest()
                route.fulfill(content_type=TYPES[file.suffix.lower()], body=body)
                return
            except (OSError, ValueError):
                pass
        blocked.append(req.url)
        route.abort()

    with tempfile.TemporaryDirectory(dir=output) as temp:
        # The browser profile and its cache stay beside the render, off the system drive.
        with sync_playwright() as p:
            browser = p.chromium.launch(executable_path=local_browser(), chromium_sandbox=True,
                env=dict(os.environ, TEMP=temp, TMP=temp, TMPDIR=temp),
                args=["--disable-background-networking", "--disable-component-update",
                      "--host-resolver-rules=MAP * ~NOTFOUND"])
            context = browser.new_context(viewport={"width": width, "height": height},
                java_script_enabled=False, offline=True, service_workers="block", accept_downloads=False)
            context.route("**/*", serve)
            page = context.new_page()
            page.goto(ORIGIN + "/index.html")
            # Only these renderer-owned controls run, never scripts from the shot.
            page.evaluate("() => Promise.all([document.fonts.ready, ...Array.from(document.images, x => x.decode())]).then(() => true)")
            fonts = page.evaluate("() => Array.from(document.fonts, f => [f.family, f.status])")
            if any(status == "error" for _, status in fonts):
                raise ValueError("A font could not be loaded")
            for i in range(frames):
                page.evaluate("""t => {
                    for (const a of document.getAnimations()) { a.pause(); a.currentTime = t; }
                }""", i * 1000 / fps)
                page.screenshot(path=sequence / f"{i:06}.png", omit_background=True)
                if blocked:
                    raise ValueError(f"Blocked unsupported request: {blocked[0]}")
            browser.close()

    movie = output / "shot.mov"
    subprocess.run([ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-n",
                    "-framerate", str(fps), "-start_number", "0", "-i", str(sequence / "%06d.png"),
                    "-an", "-c:v", "copy", str(movie)], check=True)
    report = {
        "input": source.name, "sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
        "assets": assets, "fonts": fonts, "frames": frames, "fps": fps, "size": [width, height],
        "duration": frames / fps, "track": "video", "start": 0, "movie": movie.name,
        "editable": ["trim", "position", "scale", "opacity", "effects"],
        "baked": ["text", "fonts", "images", "CSS animation"],
    }
    (output / "shot.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf8")
    print(movie)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("source", type=Path, help="Trusted local HTML with inline CSS. No scripts.")
    cli.add_argument("output", type=Path, help="A new folder. Existing folders are never reused.")
    cli.add_argument("--width", type=int, default=1920)
    cli.add_argument("--height", type=int, default=1080)
    cli.add_argument("--fps", type=int, default=30)
    cli.add_argument("--frames", type=int, required=True)
    args = cli.parse_args()
    if min(args.width, args.height, args.fps, args.frames) < 1:
        cli.error("Dimensions, fps and frame count must be positive")
    render(args.source.resolve(strict=True), args.output.resolve(), args.width, args.height,
           args.fps, args.frames)
