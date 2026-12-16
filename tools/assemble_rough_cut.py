"""Assemble explicitly chosen shots. Source files stay in place; no selection or export.
Example plan: {"video":{"width":320,"height":180,"rateNum":24,"rateDen":1},
               "shots":[{"file":"a.mp4","in":0.5,"duration":1.0}]}
Optional music: {"file":"tone.wav","volume":0.2,"fadeIn":0.25,"fadeOut":0.5}
Gain is linear from 0 to 1. Music must cover the full sequence. Camera audio stays.
Paths are relative to the plan or absolute. Times are seconds. --out must not exist.
"""

import argparse
import json
import math
import os
from pathlib import Path
import sys

from bobbycat_mcp import mcp


def source(base, name, label):
    if not isinstance(name, str) or name.startswith(("//", "\\\\")) or "://" in name:
        raise ValueError(f"{label}: expected a local file")
    path = (base / name).resolve(strict=True)
    if str(path).startswith(("//", "\\\\")) or not path.is_file():
        raise ValueError(f"{label}: expected a local file")
    return path


def preflight(call, plan, base):
    video, shots = plan["video"], plan["shots"]
    if (not isinstance(video, dict) or set(video) != {"width", "height", "rateNum", "rateDen"}
            or any(type(v) is not int or v <= 0 for v in video.values())):
        raise ValueError("Expected positive integer width, height, rateNum, rateDen")
    if not isinstance(shots, list) or not shots:
        raise ValueError("Expected a non-empty shots array")
    durations, cuts = {}, []
    for index, shot in enumerate(shots, 1):
        if not isinstance(shot, dict) or set(shot) != {"file", "in", "duration"}:
            raise ValueError(f"Shot {index}: expected file, in, duration")
        name, start, length = shot["file"], shot["in"], shot["duration"]
        path = source(base, name, f"Shot {index}")
        if (not all(type(t) in (float, int) and math.isfinite(t) for t in (start, length))
                or start < 0 or length < 1 / 60):
            raise ValueError(f"Shot {index}: invalid in-point or duration")
        if path not in durations:
            probe = call("media_probe", path=str(path))
            duration = probe.get("duration")
            if probe["kind"] != "video" or not duration or not math.isfinite(duration):
                raise ValueError(f"Shot {index}: expected a video with known duration")
            durations[path] = duration
        if start + length > durations[path] + 1e-7:
            raise ValueError(f"Shot {index} exceeds {durations[path]} seconds")
        cuts.append((path, start, length, durations[path]))
    music = None
    if "music" in plan:
        spec = plan["music"]
        if not isinstance(spec, dict) or set(spec) != {"file", "volume", "fadeIn", "fadeOut"}:
            raise ValueError("Expected music file, volume, fadeIn, fadeOut")
        params = {k: spec[k] for k in ("volume", "fadeIn", "fadeOut")}
        total = sum(cut[2] for cut in cuts)
        if (not all(type(v) in (float, int) and math.isfinite(v) and v >= 0 for v in params.values())
                or params["volume"] > 1 or params["fadeIn"] + params["fadeOut"] > total):
            raise ValueError("Invalid music gain or fades")
        file = source(base, spec["file"], "Music")
        probe = call("media_probe", path=str(file))
        full = probe.get("duration")
        if probe["kind"] != "audio" or not full or not math.isfinite(full) or full < total:
            raise ValueError("Music must be an audio file covering the entire cut")
        music = file, full, params
    return video, cuts, music


def assemble(call, plan, base, out):
    video, cuts, music = preflight(call, plan, base)
    out.mkdir()  # Reserve a new directory even if another run raced preflight.
    path = str(out / "BobbyCat")
    view = call("project_create", location=str(out), name="BobbyCat", video=video)
    lane = view["timeline"]["tracks"][-2]["id"]
    media, expected = {}, []
    cursor = 0.0
    for file, start, length, full in cuts:
        if file not in media:
            media[file] = call("media_import", path=path, file=str(file))["createdId"]
        uid = call("clip_add", path=path, mediaId=media[file], trackId=lane, start=cursor)["createdId"]
        if start:
            call("clip_trim", path=path, clipId=uid, edge="start", delta=start)
            call("clips_move", path=path, moves=[dict(clipId=uid, trackId=lane, start=cursor)])
        if start + length < full:
            call("clip_trim", path=path, clipId=uid, edge="end", delta=start + length - full)
        expected.append((uid, media[file], cursor, start, length))
        cursor += length

    if music:
        file, full, params = music
        track = view["timeline"]["tracks"][-1]["id"]
        media[file] = call("media_import", path=path, file=str(file))["createdId"]
        audio = call("clip_add", path=path, mediaId=media[file], trackId=track, start=0)["createdId"]
        if full > cursor:
            call("clip_trim", path=path, clipId=audio, edge="end", delta=cursor - full)
        call("clip_update", path=path, clipId=audio, patch=params)

    call("project_save", path=path)
    call("project_close", path=path, save=False)
    data = call("project_open", path=path)
    frame = data["project"]
    if (frame["width"] != video["width"] or frame["height"] != video["height"]
            or abs(frame["fps"] - video["rateNum"] / video["rateDen"]) > .001):
        raise RuntimeError("Frame settings changed after reopening")
    timeline = data["timeline"]
    clips = sorted(timeline["clips"], key=lambda clip: clip["start"])
    sound = None
    if music:
        sound = next((c for c in clips if c["id"] == audio), None)
        if (not sound or sound["track"] != track or sound["start"] != 0
                or sound["media"] != media[file] or abs(sound["duration"] - cursor) > .0001
                or any(abs(sound.get(k, int(k == "volume")) - v) > .0001 for k, v in params.items())):
            raise RuntimeError("Music differs from the plan after reopening")
        clips.remove(sound)
    if len(clips) != len(expected) or abs(timeline["duration"] - cursor) > .001:
        raise RuntimeError("Timeline length changed after reopening")
    for actual, (uid, source, at, start, length) in zip(clips, expected):
        if (actual["id"] != uid or actual["media"] != source or actual["track"] != lane
                or abs(actual["start"] - at) > .0001 or abs(actual["sourceStart"] - start) > .0001
                or abs(actual["duration"] - length) > .0001):
            raise RuntimeError(f"Clip {uid} differs from the plan after reopening")
    call("project_close", path=path, save=False)
    return dict(project=path, video=frame, duration=timeline["duration"], clips=clips, music=sound,
                sources={uid: str(file) for file, uid in media.items()})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", type=Path)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    try:
        if os.path.lexists(args.out):
            raise FileExistsError(f"Destination already exists: {args.out}")
        out = args.out.parent.resolve(strict=True) / args.out.name
        plan = json.loads(args.plan.read_text(encoding="utf-8-sig"))
        with mcp(args.exe, out.parent, 300, mode="headless") as call:
            result = assemble(call, plan, args.plan.resolve().parent, out)
        with (out / "rough-cut.json").open("x", encoding="utf-8") as receipt:
            json.dump(result, receipt, ensure_ascii=False, indent=2)
        print(json.dumps(result, ensure_ascii=False))
        return 0
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, IndexError, OverflowError) as exc:
        print(json.dumps(dict(error=str(exc), output=str(args.out)), ensure_ascii=False))
        return 1


if __name__ == "__main__":
    sys.exit(main())
