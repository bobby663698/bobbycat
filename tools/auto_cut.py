"""Select shots, optionally cut to music, then save and reopen a new BobbyCat project.

Python 3.11+, FFmpeg and ffprobe. Inputs are a local folder or a UTF-8 JSON array
of local video paths relative to the list. Optional music must cover the cut.
--export also renders result.mp4 and checks it. Return 0 for success, 1 for
review, 2 for bad invocation and 3 for failure. Existing outputs are never reused.
"""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

from align_rough_cut import preview
from assemble_rough_cut import assemble
from batch_export import export_one, local
from bobbycat_mcp import mcp
from select_shots import build_plan, inputs, local as existing


def save(path, value):
    with path.open("x", encoding="utf-8") as f:
        json.dump(value, f, ensure_ascii=False, indent=2)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--dir")
    source.add_argument("--list")
    parser.add_argument("--music", help="WAV, OGG, MP3 or FLAC. Align within 150 ms.")
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, help="A new directory under an existing folder")
    parser.add_argument("--export", action="store_true")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    report = dict(verdict="failed", stage="selection")
    try:
        dest = local(Path.cwd(), args.out)
        out = existing(dest.parent) / dest.name
        if os.path.lexists(out):
            raise FileExistsError(f"Destination already exists: {out}")
        plan, files = build_plan(inputs(args.dir, args.list))
        report.update(shots=len(plan["shots"]), files=files)
        with mcp(args.exe, out.parent, 300, mode="headless") as call:
            if args.music is not None:
                report["stage"] = "alignment"
                plan["music"] = dict(file=str(existing(args.music)), volume=.25, fadeIn=0, fadeOut=0)
                ends = [end for file in files for end in file["sceneEnds"]]
                beats = preview(call, plan, out.parent, "ffmpeg", .15, scene_ends=ends)
                plan = beats.pop("plan")
                report["beats"] = beats
            report["stage"] = "assembly"
            result = assemble(call, plan, out.parent, out)
        report.update(project=result["project"], duration=result["duration"])
        save(out / "plan.json", plan)
        save(out / "rough-cut.json", result)
        if args.export:
            report["stage"] = "export"
            item = dict(project=result["project"], output="result.mp4")
            export_one(item, out, args.exe, 600, report)
        else:
            report["verdict"] = "passed"
        report["stage"] = "complete"
    except (OSError, ValueError, RuntimeError, KeyError, TypeError, AttributeError,
            IndexError, ArithmeticError, subprocess.SubprocessError) as exc:
        report.update(verdict="failed", error=str(exc))
    if "project" in report:
        try:
            save(out / "receipt.json", report)
        except OSError as exc:
            report.update(verdict="failed", stage="receipt", error=str(exc))
    print(json.dumps(report, ensure_ascii=False))
    return {"passed": 0, "review": 1, "failed": 3}[report["verdict"]]


if __name__ == "__main__":
    sys.exit(main())
