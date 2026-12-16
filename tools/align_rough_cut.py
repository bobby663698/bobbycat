"""Preview a music-aligned copy of an assemble_rough_cut plan. No project edits.

Only interior cuts within --window seconds of a detected onset can move.
Keep the order, source in-points, music mix and total sequence length.
Use --out to also save a new JSON plan with absolute local media paths.
"""

import argparse
from itertools import accumulate
import json
import math
from pathlib import Path
import subprocess
import sys

from assemble_rough_cut import preflight
from bobbycat_mcp import mcp
from review_export import beat_candidates


def align(cuts, fps, onsets, window, *, analyzed_seconds=math.inf):
    """Snap left to right, leaving the next original cut feasible at each step."""
    if not math.isfinite(window) or window < 0:
        raise ValueError("Expected a finite non-negative window")
    ends = [0.0, *accumulate(length for _, _, length, _ in cuts)]
    minimum = max(1 / fps, 1 / 60)
    targets = [(round(t * fps) / fps, t) for t in onsets if 0 < t < ends[-1]]
    boundaries = []
    for i in range(1, len(cuts)):
        original = ends[i]
        _, left_in, _, left_full = cuts[i - 1]
        _, right_in, _, right_full = cuts[i]
        options = []
        for at, onset in targets:
            if max(original, at, onset) > analyzed_seconds:
                continue
            if max(abs(at - original), abs(onset - original)) > window + 1e-10:
                continue
            if (minimum <= at - ends[i - 1] <= left_full - left_in + 1e-7
                    and minimum <= ends[i + 1] - at <= right_full - right_in + 1e-7):
                options.append((abs(onset - original), at, onset))
        _, ends[i], beat = min(options, default=(0, original, None))
        boundaries.append(dict(after_shot=i, before=original, after=ends[i], beat=beat))
    return ends, boundaries


def preview(call, plan, base, ffmpeg, window, *, scene_ends=None):
    if not isinstance(plan, dict) or "music" not in plan:
        raise ValueError("Add music to the rough-cut plan before aligning shots")
    video, cuts, music = preflight(call, plan, base)
    if scene_ends is not None:
        # Auto-selection may have discarded adjacent shots or black frames.
        cuts = [(file, start, length, min(full, end))
                for (file, start, length, full), end in zip(cuts, scene_ends, strict=True)]
    audio, _, params = music
    analysis = beat_candidates(audio, ffmpeg)
    fps = video["rateNum"] / video["rateDen"]
    ends, boundaries = align(cuts, fps, analysis["onset_candidates_seconds"], window,
                             analyzed_seconds=analysis["analyzed_seconds"])
    shots = []
    for i, (path, start, length, _) in enumerate(cuts):
        duration = ends[i + 1] - ends[i]
        if abs(duration - length) < 1e-10:
            duration = length
        shots.append({"file": str(path), "in": start, "duration": duration})
    result = dict(video=video, shots=shots, music=dict(file=str(audio), **params))
    # The result must pass the assembler's real source and mix checks as well.
    _, checked, _ = preflight(call, result, base)
    if abs(sum(c[2] for c in checked) - ends[-1]) > 1e-7:
        raise RuntimeError("Sequence duration changed")
    return dict(plan=result, duration=ends[-1], analyzed_seconds=analysis["analyzed_seconds"],
                boundaries=boundaries, moved=sum(abs(b["before"] - b["after"]) > 1e-10
                                                 for b in boundaries))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", type=Path)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--window", default=0.15, type=float, help="seconds, default 0.15")
    parser.add_argument("--out", type=Path, help="new, non-existing .json plan")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    try:
        if args.out and (args.out.suffix.lower() != ".json" or args.out.exists()):
            raise ValueError("Output must be a new .json file")
        base = args.plan.resolve(strict=True).parent
        plan = json.loads(args.plan.read_text(encoding="utf-8-sig"))
        with mcp(args.exe, base, 300, mode="headless") as call:
            report = preview(call, plan, base, args.ffmpeg, args.window)
        if args.out:
            with args.out.open("x", encoding="utf-8") as f:
                json.dump(report["plan"], f, indent=2, ensure_ascii=False)
        print(json.dumps(report, ensure_ascii=False))
        return 0
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, OverflowError,
            subprocess.SubprocessError) as exc:
        print(json.dumps(dict(error=str(exc)), ensure_ascii=False))
        return 1


if __name__ == "__main__":
    sys.exit(main())
