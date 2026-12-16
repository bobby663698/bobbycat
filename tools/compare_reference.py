"""Compare a local reference video with a saved BobbyCat timeline at relative times."""
import argparse
import base64
import html
import json
import math
from pathlib import Path
import subprocess
import sys

from bobbycat_mcp import mcp


DEMUXERS = {".mp4": "mov", ".mov": "mov", ".m4v": "mov", ".mkv": "matroska", ".webm": "matroska"}


def checked_run(tool, args):
    result = subprocess.run([tool, *args], capture_output=True, timeout=25)
    if result.returncode:
        raise RuntimeError(result.stderr.decode("utf-8", "replace").strip()[-600:])
    return result.stdout


def source_args(reference):
    if not reference.is_file() or reference.suffix.lower() not in DEMUXERS:
        raise ValueError("Choose a local MP4, MOV, M4V, MKV or WebM video.")
    return ["-protocol_whitelist", "file,pipe", "-f", DEMUXERS[reference.suffix.lower()]]


def reference_duration(tool, reference, source):
    raw = checked_run(tool, ["-v", "error", *source, "-select_streams", "v:0",
                            "-show_entries", "stream=duration:format=duration",
                            "-of", "json", str(reference)])
    meta = json.loads(raw)
    if not meta.get("streams"):
        raise ValueError("The reference has no video stream.")
    for value in (meta["streams"][0].get("duration"), meta.get("format", {}).get("duration")):
        try:
            duration = float(value)
        except (TypeError, ValueError):
            continue
        if math.isfinite(duration) and duration > 0:
            return duration
    raise ValueError("Could not determine the reference video duration.")


def reference_frame(ffmpeg, reference, source, seconds):
    image = checked_run(ffmpeg, ["-nostdin", "-v", "error", "-threads", "1",
                                "-ss", f"{seconds:.6f}", *source, "-i", str(reference),
                                "-map", "0:v:0", "-frames:v", "1", "-vf",
                                "scale=320:320:force_original_aspect_ratio=decrease",
                                "-c:v", "png", "-threads", "1", "-f", "image2pipe", "pipe:1"])
    if not image.startswith(b"\x89PNG\r\n\x1a\n"):
        raise RuntimeError(f"No decodable reference frame at {seconds:.3f}s.")
    return base64.b64encode(image).decode("ascii")


def timeline_frame(call, project, seconds, width, height):
    reply = call("preview_frame", path=str(project), time=seconds, width=width, height=height)
    encoded = next((c["data"] for c in reply["content"]
                    if c.get("type") == "image" and c.get("mimeType") == "image/png"), "")
    if not base64.b64decode(encoded, validate=True).startswith(b"\x89PNG\r\n\x1a\n"):
        raise RuntimeError(f"BobbyCat returned no timeline frame at {seconds:.3f}s.")
    return encoded


def timecode(seconds):
    total = round(seconds * 1000)
    minutes, rest = divmod(total, 60_000)
    hours, minutes = divmod(minutes, 60)
    return f"{hours:02}:{minutes:02}:{rest//1000:02}.{rest%1000:03}"


def report_html(reference, project, frames):
    def cell(label, seconds, png):
        tc = timecode(seconds)
        return (f'<figure><img alt="{label} {tc}" src="data:image/png;base64,{png}">'
                f'<figcaption>{label} {tc}</figcaption></figure>')

    rows = "\n".join(f"<section>{cell('参考片', rt, r)}{cell('BobbyCat 时间线', ct, c)}</section>"
                     for rt, r, ct, c in frames)
    return f"""<!doctype html>
<html lang="zh-CN"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>BobbyCat 参考片对照</title>
<style>
body{{background:#171819;color:#eee;font:16px system-ui,sans-serif;margin:24px auto;padding:0 16px;max-width:760px}}
section{{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:12px;margin:12px 0}}
figure{{margin:0;background:#232528;padding:8px}}img{{display:block;width:100%;height:180px;object-fit:contain}}
figcaption{{margin-top:6px;font-variant-numeric:tabular-nums}}
</style>
<h1>BobbyCat 参考片对照</h1>
<p>{html.escape(reference.name)} 和 {html.escape(project.name)}</p>
{rows}
</html>
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("--project", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True, help="New HTML report")
    parser.add_argument("--reference-start", type=float, default=0)
    parser.add_argument("--timeline-start", type=float, default=0)
    parser.add_argument("--duration", type=float, required=True)
    parser.add_argument("--count", type=int, choices=range(1, 9), default=4)
    parser.add_argument("--exe", type=Path, default=Path(__file__).resolve().parents[1] / "bobbycat.exe")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    args = parser.parse_args()
    try:
        numbers = (args.reference_start, args.timeline_start, args.duration)
        if not all(math.isfinite(n) and n >= 0 for n in numbers) or args.duration == 0:
            raise ValueError("Choose finite non-negative start times and a positive duration.")
        if args.out.suffix.lower() != ".html" or args.out.exists():
            raise ValueError("Choose a new .html output file.")
        project = args.project.resolve(strict=True)
        if not (project / "concat.json").is_file():
            raise ValueError("Choose a saved BobbyCat project.")
        reference = args.reference.resolve(strict=True)
        source = source_args(reference)
        limit = reference_duration(args.ffprobe, reference, source)
        if args.reference_start + args.duration > limit + 1e-6:
            raise ValueError("The reference range extends beyond the video.")
        offsets = [args.duration * (i + 0.5) / args.count for i in range(args.count)]
        ref = [(args.reference_start + x, reference_frame(args.ffmpeg, reference, source,
                                                         args.reference_start + x)) for x in offsets]
        frames = []
        with mcp(args.exe, project, 100, mode="headless", raw=True) as call:
            call("project_open", path=str(project))
            result = call("timeline_read", path=str(project))["structuredContent"]
            timeline, settings = result["timeline"], result["project"]
            if args.timeline_start + args.duration > timeline["duration"] + 1e-6:
                raise ValueError("The selected range extends beyond the saved timeline.")
            w, h = settings["width"], settings["height"]
            scale = min(1, 320 / max(w, h))
            for offset, (rt, png) in zip(offsets, ref):
                ct = args.timeline_start + offset
                edited = timeline_frame(call, project, ct, max(1, round(w*scale)), max(1, round(h*scale)))
                frames.append((rt, png, ct, edited))
        with args.out.open("x", encoding="utf-8") as output:
            output.write(report_html(reference, project, frames))
    except (OSError, ValueError, RuntimeError, KeyError, subprocess.SubprocessError) as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
