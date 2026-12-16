"""Run with a BobbyCat portable directory. No user project, GUI or network."""
import hashlib
import json
from pathlib import Path
from contextlib import nullcontext
from unittest.mock import patch
import shutil
import subprocess
import sys
import tempfile

import batch_export


def timeout_case(project, root):
    # A simulated poll that times out must cancel the correct job and keep its partial file.
    calls = []

    def call(name, **args):
        calls.append(name)
        if name == "export_start":
            Path(args["output"]).write_bytes(b"partial")
            return {"job": "slow"}
        if name == "export_wait":
            return {"state": "running"}
        if name == "export_cancel":
            assert args["job"] == "slow"

    row = {}
    item = dict(project=project.name, output="timeout.mp4")
    with patch.object(batch_export, "mcp", return_value=nullcontext(call)), \
            patch.object(batch_export.time, "monotonic", side_effect=[0, 1, 4]):
        try:
            batch_export.export_one(item, root, None, 3, row)
        except TimeoutError:
            assert row["state"] == "timeout"
        else:
            raise AssertionError("timeout expected")
    assert calls == ["project_open", "export_start", "export_wait", "export_cancel"]
    assert not (root / "timeout.mp4").exists()
    assert (Path(row["staging"]) / "render.mp4").read_bytes() == b"partial"
    print("PASS: simulated timeout cancelled the right job and kept the partial output")


def exercise(root, portable):
    (root / "portable").mkdir()
    exe = root / "bobbycat.exe"
    for file in [portable / exe.name, *portable.glob("*.dll")]:
        shutil.copyfile(file, root / file.name)
    with exe.open("rb") as stream:
        print("EXE", hashlib.file_digest(stream, "sha256").hexdigest())
    project = root / "合成工程"
    video, audio = root / "video.mp4", root / "audio.wav"
    for path, source in [(video, "testsrc2=size=192x108:rate=24"), (audio, "sine")]:
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", source,
                        "-t", "1", "-c:v", "mpeg4", path], check=True, timeout=15)
    with batch_export.mcp(exe, root, 60, mode="headless") as call:
        assert Path(call("concat_version")["dirs"]["data"]).resolve() == (root / "portable")
        data = call("project_create", location=str(root), name=project.name,
                    video=dict(width=192, height=108, rateNum=24, rateDen=1))
        tracks = data["timeline"]["tracks"]
        for file, track in [(video, tracks[-2]), (audio, tracks[-1])]:
            uid = call("media_import", path=str(project), file=str(file))["createdId"]
            call("clip_add", path=str(project), mediaId=uid, trackId=track["id"], start=0.0)
        call("project_save", path=str(project))
        call("project_close", path=str(project), save=False)

    timeout_case(project, root)
    doc = (project / "concat.json").read_bytes()
    existing = root / "existing.mp4"
    existing.write_bytes(b"keep me")
    manifest, report = root / "jobs.json", root / "receipts.jsonl"
    tasks = [
        dict(project=project.name, output=existing.name),
        dict(project=project.name, output="bad.mp4", options=dict(codec="invalid")),
        dict(project=project.name, output="new.mp4", options=dict(codec="h264", preset="ultrafast")),
    ]
    manifest.write_text(json.dumps(tasks), encoding="utf-8")
    cmd = [sys.executable, "-B", batch_export.__file__, manifest, "--exe", exe,
           "--report", report, "--timeout", "60"]
    result = subprocess.run(cmd, timeout=150)
    records = [json.loads(line) for line in report.read_text(encoding="utf-8").splitlines()]
    print(records)
    assert result.returncode == 3
    assert [r["verdict"] for r in records] == ["failed", "failed", "passed"]
    assert existing.read_bytes() == b"keep me" and not (root / "bad.mp4").exists()
    assert (project / "concat.json").read_bytes() == doc
    assert (root / "new.mp4").stat().st_size > 0
    assert records[-1]["review"]["decoded_frames"] == 24
    print("PASS: occupied path and rejected export preserved the next task; project unchanged")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as scratch:
        exercise(Path(scratch).resolve(), Path(sys.argv[1]).resolve())
