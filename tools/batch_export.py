"""Export saved BobbyCat projects sequentially. Python 3.11+, FFmpeg and ffprobe.
Input JSON array: [{"project":"cut","output":"new.mp4","options":{"crf":20}}]
Relative paths use the manifest's directory. Outputs and JSONL report must be new.
Exit 0 all passed, 1 review needed, 2 bad invocation, 3 one or more failed.
"""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from bobbycat_mcp import mcp
from review_export import review_job


def local(base, value):
    if not isinstance(value, str) or not value.strip() or "\0" in value:
        raise ValueError("Expected a local path")
    path = Path(value)
    if value.startswith(("\\\\", "//")) or (path.anchor and not path.is_absolute()):
        raise ValueError("Expected a local absolute or relative path")
    if os.name == "nt":
        if ":" in value[len(path.drive):] or (
            os.path.isreserved(value) if hasattr(os.path, "isreserved") else path.is_reserved()
        ):
            raise ValueError("Reserved Windows path")
    return base / path


def export_one(item, base, exe, timeout, row):
    if not isinstance(item, dict) or set(item) - {"project", "output", "options"}:
        raise ValueError("Expected project, output and optional options")
    project = local(base, item["project"]).resolve(strict=True)
    target = local(base, item["output"])
    target = target.parent.resolve(strict=True) / target.name
    row.update(project=str(project), output=str(target))
    if not project.is_dir() or target.suffix.lower() != ".mp4" or not target.parent.is_dir():
        raise ValueError("Expected a saved project folder and a new .mp4 in an existing folder")
    if os.path.lexists(target):
        raise FileExistsError(f"Output already exists: {target}")
    options = item.get("options", {})
    allowed = {"width", "height", "rateNum", "rateDen", "codec", "tenBit", "colorRange",
               "hdr", "crf", "preset"}
    if not isinstance(options, dict) or set(options) - allowed:
        raise ValueError("Unknown export option")

    # Never let the encoder overwrite a file that appeared after validation.
    folder = Path(tempfile.mkdtemp(dir=target.parent, prefix=".bobbycat-export-"))
    movie = folder / "render.mp4"
    row["staging"] = str(folder)
    deadline = time.monotonic() + timeout
    try:
        with mcp(exe, folder, timeout, mode="headless") as call:
            call("project_open", path=str(project))
            started = call("export_start", path=str(project), output=str(movie), **options)
            job = row["job"] = started["job"]
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    row["state"] = "timeout"
                    call("export_cancel", job=job)
                    raise TimeoutError(f"Export exceeded {timeout}s")
                status = call("export_wait", job=job, timeoutSeconds=min(30, max(1, int(remaining))))
                if status["state"] != "running":
                    break
            row["state"] = status["state"]
            call("project_close", path=str(project), save=False)
        qc = row["review"] = review_job(status, movie, expected_job=job)
        if qc["verdict"] not in ("passed", "review"):
            raise RuntimeError(str(qc.get("error") or qc["issues"])[:400])
        if os.name == "nt":
            movie.rename(target)  # Windows rename refuses an existing destination.
        else:
            os.link(movie, target)
            movie.unlink()
        qc["file"] = str(target)
        row["verdict"] = qc["verdict"]
    finally:
        try:
            folder.rmdir()
            row.pop("staging")
        except OSError:
            pass  # Retain partial files and their location in the receipt.


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--timeout", type=int, default=600, help="Per-export limit in seconds")
    args = parser.parse_args()
    try:
        exe = args.exe.resolve(strict=True)
        tasks = json.loads(args.manifest.read_text(encoding="utf-8-sig"))
        if not exe.is_file() or not isinstance(tasks, list) or not tasks:
            parser.error("Expected a BobbyCat executable and a non-empty list")
        if not 2 <= args.timeout <= 86400 or args.report.suffix.lower() != ".jsonl":
            parser.error("Expected 2..86400 seconds and a new .jsonl report")
        report = args.report.open("x", encoding="utf-8")
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    code = 0
    with report:
        for index, item in enumerate(tasks, 1):
            row = dict(index=index, verdict="failed")
            try:
                export_one(item, args.manifest.resolve().parent, exe, args.timeout, row)
            except (OSError, ValueError, RuntimeError, KeyError, TypeError, AttributeError,
                    subprocess.SubprocessError) as exc:
                row["error"] = str(exc)
            report.write(json.dumps(row, ensure_ascii=False) + "\n")
            report.flush()
            code = max(code, {"passed": 0, "review": 1, "failed": 3}[row["verdict"]])
    return code


if __name__ == "__main__":
    sys.exit(main())
