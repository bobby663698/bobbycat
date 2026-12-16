"""Select local shot candidates for assemble_rough_cut.py without editing media.

Pass --dir for one folder, or --list for a UTF-8 JSON array of file names relative
to the list. The first selected video supplies canvas and frame rate. The output
is a new plan in seconds. Stdout gives the sampled boundaries for manual review.
"""

import argparse
from fractions import Fraction
import json
import math
import os
from pathlib import Path
import subprocess
import sys


EXTENSIONS = {".mp4", ".mov", ".mkv", ".webm"}
HZ = 4
FRAME = 32 * 18 * 3  # RGB24, deliberately small for simple frame comparisons.


def local(path, base=None):
    name = str(path)
    if not name or name.startswith(("//", "\\\\")) or "://" in name:
        raise ValueError("请选择本地文件或目录")
    path = (base / name if base else Path(name)).resolve(strict=True)
    if str(path).startswith(("//", "\\\\")):
        raise ValueError("请使用本地路径")
    return path


def inputs(folder, manifest):
    if folder is not None:
        root = local(folder)
        names = sorted((p for p in root.iterdir() if p.suffix.lower() in EXTENSIONS
                        and not p.is_symlink() and p.is_file()), key=lambda p: p.name.casefold())
    else:
        file = local(manifest)
        items = json.loads(file.read_text(encoding="utf-8-sig"))
        if not isinstance(items, list) or not all(isinstance(x, str) for x in items):
            raise ValueError("文件清单应为 JSON 字符串数组")
        names = [local(item, file.parent) for item in items]
    if not names or any(not p.is_file() or p.suffix.lower() not in EXTENSIONS for p in names):
        raise ValueError("请选择本地 MP4、MOV、MKV 或 WebM 视频")
    return list(dict.fromkeys(names))


def run(command):
    return subprocess.run(
        command, capture_output=True, timeout=300, check=True,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    ).stdout


def sample(path):
    mux = "mov" if path.suffix.lower() in (".mp4", ".mov") else "matroska"
    source = ["-protocol_whitelist", "file,pipe", "-f", mux]
    if mux == "mov":
        source += ["-enable_drefs", "0"]
    source += ["-i", str(path)]
    info = json.loads(run(["ffprobe", "-v", "error", *source, "-select_streams", "V:0",
                           "-show_entries", "format=duration:stream=width,height,avg_frame_rate,"
                           "duration:stream_side_data=rotation", "-of", "json"]))
    if not info["streams"]:
        raise ValueError(f"没有视频轨道 {path}")
    stream = info["streams"][0]
    duration = float(info["format"]["duration"])
    if "duration" in stream:
        duration = min(duration, float(stream["duration"]))
    if not math.isfinite(duration) or not 0 < duration <= 3600:
        raise ValueError(f"需要时长明确且不超过一小时的视频 {path}")
    rate = Fraction(stream["avg_frame_rate"])
    if rate <= 0:
        raise ValueError(f"视频帧率无效 {path}")
    w, h = stream["width"], stream["height"]
    if any(s.get("rotation", 0) % 180 == 90 for s in stream.get("side_data_list", [])):
        w, h = h, w
    video = dict(width=w, height=h, rateNum=rate.numerator, rateDen=rate.denominator)
    raw = run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", *source,
               "-map", "0:V:0", "-vf", f"fps={HZ}:round=up,scale=32:18:flags=area",
               "-frames:v", str(3600 * HZ), "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1"])
    if not raw or len(raw) % FRAME:
        raise ValueError(f"抽帧失败 {path}")
    return video, min(duration, len(raw) / FRAME / HZ), raw


def select(path):
    video, end, raw = sample(path)
    spans = []
    start = 0
    previous = None
    black = False
    for offset in range(0, len(raw), FRAME):
        at = offset / FRAME / HZ
        if at >= end:
            break
        frame = raw[offset:offset + FRAME]
        dark = sum(frame) < FRAME * 10
        if previous is not None and (dark != black or
                sum(abs(a - b) for a, b in zip(previous, frame)) >= FRAME * 50):
            spans.append((start, at, black))
            start = at
        previous, black = frame, dark
    spans.append((start, end, black))
    shots, scene_ends = [], []
    for left, right, dark in spans:
        if dark or right - left < .5:
            continue
        # Choose the center of a long scene and keep whole sample intervals.
        length = min(4, math.floor((right - left) * HZ) / HZ)
        at = left + math.floor((right - left - length) * HZ / 2) / HZ
        shots.append({"file": str(path), "in": at, "duration": length})
        scene_ends.append(right)
    return video, shots, dict(file=str(path), spans=spans, selected=len(shots), sceneEnds=scene_ends)


def build_plan(paths):
    plan = dict(shots=[])
    reports = []
    for path in paths:
        video, shots, report = select(path)
        reports.append(report)
        if shots:
            plan.setdefault("video", video)
            plan["shots"].extend(shots)
    if not plan["shots"]:
        raise ValueError("未找到至少半秒的非黑场镜头")
    return plan, reports


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--dir")
    source.add_argument("--list")
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    try:
        out = local(args.out.parent) / args.out.name
        if os.path.lexists(out):
            raise FileExistsError(f"输出文件已存在 {out}")
        plan, reports = build_plan(inputs(args.dir, args.list))
        with out.open("x", encoding="utf-8") as f:
            json.dump(plan, f, ensure_ascii=False, indent=2)
        print(json.dumps(dict(plan=str(out), sampleHz=HZ, files=reports), ensure_ascii=False))
        return 0
    except (OSError, ValueError, KeyError, ZeroDivisionError, subprocess.SubprocessError) as exc:
        print(json.dumps(dict(error=str(exc)), ensure_ascii=False))
        return 1


if __name__ == "__main__":
    sys.exit(main())
