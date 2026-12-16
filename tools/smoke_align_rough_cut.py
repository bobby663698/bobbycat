"""Offline smoke test with a portable BobbyCat folder, Python and FFmpeg."""

import hashlib
import json
import math
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import wave

import align_rough_cut as aligner
import assemble_rough_cut


def check_boundaries():
    left = ("left", .5, .92, 1.42)
    right = ("right", .5, 1.08, 2.0)
    cuts = [left, right]
    # 1s is closer but the first source cannot extend, so use 0.8s.
    assert aligner.align(cuts, 25, [.8, 1.0], .15)[0] == [0, .8, 2]
    assert aligner.align(cuts, 25, [1.0], .15)[0] == [0, .92, 2]
    assert aligner.align(cuts, 25, [.8], .15, analyzed_seconds=.9)[0] == [0, .92, 2]
    assert aligner.align(cuts, 25, [.8], .1)[0] == [0, .92, 2]
    assert aligner.align(cuts, 25, [], .15)[0] == [0, .92, 2]
    assert aligner.align([left], 25, [.8], .15)[0] == [0, .92]
    tight = [left, ("right", .5, 1.08, 1.58)]
    assert aligner.align(tight, 25, [.8], .15)[0] == [0, .92, 2]
    crowded = [("a", 0, .95, 3), ("b", 0, .1, 3), ("c", 0, .95, 3)]
    assert aligner.align(crowded, 24, [1], .15)[0] == [0, 1, 1.05, 2]
    assert aligner.align(cuts, 25, [.86], .15)[0] == [0, .88, 2]
    for invalid in (-.01, math.inf, math.nan):
        try:
            aligner.align(cuts, 25, [.8], invalid)
        except ValueError:
            continue
        raise AssertionError("invalid window accepted")


def smoke(root, package):
    exe = root / "bobbycat.exe"
    (root / "portable").mkdir()
    for file in [package / exe.name, *package.glob("*.dll")]:
        shutil.copyfile(file, root / file.name)
    with exe.open("rb") as f:
        print("EXE", hashlib.file_digest(f, "sha256").hexdigest())
    source = root / "素材.mp4"
    audio = root / "节拍.wav"
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                    "color=blue:s=320x180:r=24:d=5", "-c:v", "mpeg4", source],
                   check=True, timeout=15)
    with wave.open(str(audio), "wb") as f:
        f.setparams((1, 2, 8000, 0, "NONE", ""))
        f.writeframes((bytes(8000 * 2) + b"\x00\x40" * 160 + bytes(7840 * 2)
                       + b"\x00\x40" * 160 + bytes(15840 * 2)))
    plan = dict(video=dict(width=320, height=180, rateNum=24, rateDen=1),
                music=dict(file=audio.name, volume=.25, fadeIn=.1, fadeOut=.5),
                shots=[{"file": source.name, "in": i, "duration": d}
                       for i, d in enumerate([.9, 1.2, .9])])
    src = root / "计划.json"
    src.write_text(json.dumps(plan), encoding="utf-8")
    original = [p.read_bytes() for p in (src, source, audio)]
    outdir = root / "方案"
    outdir.mkdir()
    out = outdir / "卡点.json"

    def invoke(tool, path, *args, expected=0):
        proc = subprocess.run([sys.executable, "-B", tool.__file__, path, "--exe", exe, *args],
                              capture_output=True, timeout=90, encoding="utf-8")
        assert proc.returncode == expected, (proc.returncode, proc.stdout, proc.stderr)
        return json.loads(proc.stdout)

    first = invoke(aligner, src)
    assert not list(outdir.iterdir())
    assert first["moved"] == 2 and first["duration"] == 3, first
    assert [b["after"] for b in first["boundaries"]] == [1, 2]
    assert invoke(aligner, src, "--out", out) == first
    assert json.loads(out.read_text(encoding="utf-8")) == first["plan"]
    saved = out.read_bytes()
    invoke(aligner, src, "--out", out, expected=1)
    invoke(aligner, src, "--out", src, expected=1)
    assert out.read_bytes() == saved
    doc = invoke(assemble_rough_cut, out, "--out", root / "卡点工程")
    assert doc["duration"] == 3 and doc["music"]["volume"] == .25
    assert [(c["start"], c["sourceStart"], c["duration"]) for c in doc["clips"]] == [
        (0, 0, 1), (1, 1, 1), (2, 2, 1)]
    bad = root / "bad.json"
    plan["shots"][-1]["in"] = 4.8
    bad.write_text(json.dumps(plan), encoding="utf-8")
    assert "exceeds" in invoke(aligner, bad, "--out", root / "out.json", expected=1)["error"]
    assert not (root / "out.json").exists()
    assert original == [p.read_bytes() for p in (src, source, audio)]
    print("PASS", first["boundaries"], "reopened", doc["duration"], "seconds, sources unchanged")


if __name__ == "__main__":
    check_boundaries()
    with TemporaryDirectory() as directory:
        smoke(Path(directory).resolve(), Path(sys.argv[1]).resolve())
