"""Run with the path to a portable BobbyCat directory. No desktop, account or network."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import assemble_rough_cut


def test(root, package):
    (root / "portable").mkdir()
    exe = root / "bobbycat.exe"
    for file in [package / exe.name, *package.glob("*.dll")]:
        shutil.copyfile(file, root / file.name)
    with exe.open("rb") as f:
        print("EXE", hashlib.file_digest(f, "sha256").hexdigest())
    for color in ("red", "blue"):
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                        f"color={color}:s=320x180:r=24:d=3", "-c:v", "mpeg4",
                        root / f"{color}.mp4"], check=True, timeout=15)
    plan = dict(video=dict(width=320, height=180, rateNum=24, rateDen=1), shots=[
        {"file": "red.mp4", "in": .25, "duration": 1.25},
        {"file": "blue.mp4", "in": 1.5, "duration": 1.5},
    ])
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                    "sine=duration=4", root / "song.wav"], check=True, timeout=15)
    plan["music"] = dict(file="song.wav", volume=.25, fadeIn=.1, fadeOut=.5)
    source = root / "plan.json"
    out = root / "粗剪"

    def run():
        source.write_text(json.dumps(plan), encoding="utf-8")
        cmd = [sys.executable, "-B", assemble_rough_cut.__file__, source, "--exe", exe, "--out", out]
        result = subprocess.run(cmd, timeout=75, capture_output=True, encoding="utf-8")
        print(result.returncode, result.stdout, result.stderr)
        return result.returncode

    plan["shots"][1]["duration"] = 2
    assert run() == 1 and not out.exists()
    plan["shots"][1]["duration"] = 1.5
    plan["music"]["fadeIn"] = 3
    assert run() == 1 and not out.exists()
    plan["music"]["fadeIn"] = .1
    assert run() == 0
    receipt = json.loads((out / "rough-cut.json").read_text(encoding="utf-8"))
    assert receipt["duration"] == 2.75
    assert [(c["sourceStart"], c["start"], c["duration"]) for c in receipt["clips"]] == [
        (.25, 0, 1.25), (1.5, 1.25, 1.5)]
    music = receipt["music"]
    assert music["duration"] == 2.75 and music["volume"] == .25
    assert music["fadeIn"] == .1 and music["fadeOut"] == .5
    doc = out / "BobbyCat" / "concat.json"
    original = doc.read_bytes()
    assert run() == 1 and doc.read_bytes() == original
    print("PASS: two clips, trim, music, fades, save, reopen, overrun rejected and existing project unchanged")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        test(Path(directory).resolve(), Path(sys.argv[1]).resolve())
