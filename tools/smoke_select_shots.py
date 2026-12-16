"""Synthetic directory and file-list selection plus a headless BobbyCat round trip."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def test(root, package, assembler):
    root.mkdir()
    folder = root / "素材"
    folder.mkdir()

    def make(file, colors):
        sources = []
        for color, duration in colors:
            sources += ["-f", "lavfi", "-i", f"color={color}:s=320x180:r=24:d={duration}"]
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", *sources, "-filter_complex",
                        f"concat=n={len(colors)}:v=1:a=0", "-c:v", "mpeg4", file],
                       check=True, timeout=30)

    first, second = folder / "01 视频.mp4", folder / "02.MOV"
    make(first, [("red", 1), ("black", .75), ("blue", 1.25), ("yellow", 1)])
    make(second, [("green", 6)])
    (folder / "skip.txt").write_text("ignored", encoding="utf-8")
    original = [p.read_bytes() for p in (first, second)]

    def run(*args, code=0):
        result = subprocess.run([sys.executable, "-B", *args], cwd=root, capture_output=True,
                                encoding="utf-8", timeout=120)
        print(result.returncode, result.stdout, result.stderr)
        assert result.returncode == code, args
        return json.loads(result.stdout)

    tool = Path(__file__).with_name("select_shots.py").resolve()
    plan = root / "plan.json"
    report = run(tool, "--dir", folder, "--out", plan)
    assert report["files"][0]["spans"] == [
        [0, 1, False], [1, 1.75, True], [1.75, 3, False], [3, 4, False]]
    (root / "analysis.json").write_text(json.dumps(report, ensure_ascii=False, indent=2),
                                        encoding="utf-8")
    raw = plan.read_bytes()
    selected = json.loads(raw)
    assert selected["video"] == dict(width=320, height=180, rateNum=24, rateDen=1)
    assert [(s["in"], s["duration"]) for s in selected["shots"]] == [
        (0, 1), (1.75, 1.25), (3, 1), (1, 4)]
    run(tool, "--dir", folder, "--out", plan, code=1)
    assert plan.read_bytes() == raw
    source = root / "list.json"
    reverse = root / "reverse.json"
    source.write_text(json.dumps([str(p.relative_to(root)) for p in (second, first, second)]),
                      encoding="utf-8")
    run(tool, "--list", source, "--out", reverse)
    assert json.loads(reverse.read_bytes())["shots"] == selected["shots"][-1:] + selected["shots"][:-1]
    rejected = root / "rejected.json"
    for item in ("https://invalid.example/video.mp4", "素材/skip.txt"):
        wrong = root / "invalid.json"
        wrong.write_text(json.dumps([item]), encoding="utf-8")
        run(tool, "--list", wrong, "--out", rejected, code=1)
        assert not rejected.exists()
    dark = root / "dark"
    dark.mkdir()
    make(dark / "black.mp4", [("black", 2)])
    run(tool, "--dir", dark, "--out", rejected, code=1)
    assert not rejected.exists()

    with tempfile.TemporaryDirectory(dir=root) as tmp:
        runtime = Path(tmp)
        (runtime / "portable").mkdir()
        exe = runtime / "bobbycat.exe"
        for file in [package / exe.name, *package.glob("*.dll")]:
            shutil.copyfile(file, runtime / file.name)
        with exe.open("rb") as f:
            print("EXE", hashlib.file_digest(f, "sha256").hexdigest())
        receipt = run(assembler, plan, "--exe", exe, "--out", root / "粗剪")
    assert receipt["duration"] == 7.25
    assert [(c["sourceStart"], c["start"], c["duration"]) for c in receipt["clips"]] == [
        (0, 0, 1), (1.75, 1, 1.25), (3, 2.25, 1), (1, 3.25, 4)]
    assert [p.read_bytes() for p in (first, second)] == original
    print("PASS: folder, ordered list, dark gap, cut, trim, rejection, save/reopen, source bytes")


if __name__ == "__main__":
    # Arguments: new evidence directory, package directory, optional assembler path.
    sys.stdout.reconfigure(encoding="utf-8")
    assembler = Path(sys.argv[3]) if len(sys.argv) > 3 else Path(__file__).with_name("assemble_rough_cut.py")
    test(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), assembler.resolve(strict=True))
