"""Run with a portable package path. No GUI, account, user media or network."""

from array import array
import hashlib
import json
import math
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import wave


def smoke(root, package):
    (root / "portable").mkdir()
    exe = root / "bobbycat.exe"
    for file in [package / exe.name, *package.glob("*.dll")]:
        shutil.copyfile(file, root / file.name)
    with exe.open("rb") as f:
        print("EXE", hashlib.file_digest(f, "sha256").hexdigest())
    folder = root / "素材"
    folder.mkdir()
    first, second = folder / "1.mp4", folder / "2.mp4"
    for path, colors in ((first, ["red:d=1", "black:d=0.75", "blue:d=6"]), (second, ["green:d=6"])):
        cmd = ["ffmpeg", "-nostdin", "-v", "error"]
        for color in colors:
            cmd += ["-f", "lavfi", "-i", f"color={color}:s=192x108:r=24"]
        subprocess.run([*cmd, "-filter_complex", f"concat=n={len(colors)}:v=1:a=0",
                        "-c:v", "mpeg4", path], check=True, timeout=20)
    music, short = root / "配乐.wav", root / "short.wav"
    for path, seconds in ((music, 10), (short, 1)):
        with wave.open(str(path), "wb") as f:
            f.setparams((1, 2, 8000, 0, "NONE", ""))
            samples = array("h")
            for i in range(8000 * seconds):
                pulse = 8800 <= i < 8960 or 40640 <= i < 40800
                samples.append(int((26000 if pulse else 2000) * math.sin(math.pi * i / 8)))
            f.writeframes(samples.tobytes())
    listing = root / "list.json"
    listing.write_text(json.dumps(["素材/2.mp4", "素材/1.mp4"]), encoding="utf-8")
    sources = (first, second, music, listing)
    original = [p.read_bytes() for p in sources]

    def run(out, *args, code=0):
        tool = Path(__file__).with_name("auto_cut.py").resolve()
        proc = subprocess.run([sys.executable, "-B", tool, "--exe", exe, "--out", out, *args],
                              cwd=root, capture_output=True, timeout=180, encoding="utf-8")
        assert proc.returncode == code, (proc.stdout, proc.stderr)
        return json.loads(proc.stdout)

    out = root / "剪辑结果"
    rejected = run(out, "--dir", folder, "--music", short, code=3)
    assert rejected["stage"] == "alignment" and not out.exists()
    report = run(out, "--dir", folder, "--music", music, "--export")
    assert report == json.loads((out / "receipt.json").read_bytes())
    assert report["verdict"] == "passed" and report["duration"] == 9
    assert report["review"]["decoded_frames"] == 216 and report["review"]["audio"]
    assert (out / "result.mp4").stat().st_size > 0
    # Extending the first shot would leak the rejected black scene into the cut.
    a, b = report["beats"]["boundaries"]
    assert a["before"] == a["after"] == 1 and a["beat"] is None
    assert b["before"] == 5 and abs(b["after"] - 122 / 24) < 1e-6
    doc = json.loads((out / "rough-cut.json").read_bytes())
    assert len(doc["clips"]) == 3 and doc["music"]["volume"] == .25
    assert abs(doc["clips"][2]["start"] - b["after"]) < .0001
    files = [out / name for name in ("plan.json", "BobbyCat/concat.json", "receipt.json", "result.mp4")]
    saved = [file.read_bytes() for file in files]
    run(out, "--dir", folder, "--export", code=3)
    assert saved == [file.read_bytes() for file in files]
    plain = root / "不配乐"
    run(plain, "--list", listing)
    assert not (plain / "result.mp4").exists()
    plan = json.loads((plain / "plan.json").read_bytes())
    assert "music" not in plan and Path(plan["shots"][0]["file"]) == second
    assert [p.read_bytes() for p in sources] == original
    print("PASS", report["beats"], report["review"])


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        smoke(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
