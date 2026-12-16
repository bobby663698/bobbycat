"""Offline test: python -B smoke_apply_srt.py PATH_TO_PORTABLE. Uses a scratch copy only."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from contextlib import nullcontext
from unittest.mock import patch

import apply_srt
from bobbycat_mcp import mcp

SRT = """1
00:00:00,100 --> 00:00:00,800
开始前

2
00:00:00,800 --> 00:00:02,200
湖景第一行
第二行

00:00:02.500 --> 00:00:03,400
中文标点，保留！

4
00:00:03,000 --> 00:00:04,000
结束后"""
EXPECTED = [
    dict(start=1, end=2.2, text="湖景第一行\n第二行"),
    dict(start=2.5, end=3, text="中文标点，保留！"),
]


def rejects(fn, *args):
    try:
        fn(*args)
    except ValueError:
        return
    raise AssertionError("expected validation error")


def verify(root, portable):
    srt = root / "中文口播.srt"
    srt.write_bytes(("\ufeff" + SRT.replace("\n", "\r\n")).encode("utf-8"))
    cues = apply_srt.select_cues(srt.read_text(encoding="utf-8"), 1, 3)
    assert cues == EXPECTED
    cmd = [sys.executable, "-B", "-X", "utf8", apply_srt.__file__, str(srt), "--start", "1", "--end", "3"]
    assert json.loads(subprocess.check_output(cmd, timeout=15)) == dict(mode="preview", captions=cues)
    for bad in ["", "1\nbad", SRT.replace("00:00:00,100", "00:79:00,100"),
                SRT.replace("00:00:02,200", "00:00:00,200"),
                SRT.replace("\n\n2\n", "\n2\n"), SRT.replace("结束后", "")]:
        rejects(apply_srt.select_cues, bad, 1, 3)
    for start, end in [(4, 5), (1, 1), (-1, 2), (1, float("inf")), (float("nan"), 2)]:
        rejects(apply_srt.select_cues, SRT, start, end)
    print("PASS UTF-8 BOM, CRLF, Chinese multiline, preview only, invalid cues and clipping")
    (root / "portable").mkdir()
    for file in [portable / "bobbycat.exe", *portable.glob("*.dll")]:
        shutil.copyfile(file, root / file.name)
    exe = root / "bobbycat.exe"
    with exe.open("rb") as stream:
        print("EXE", hashlib.file_digest(stream, "sha256").hexdigest())
    video = root / "合成视频.mp4"
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                    "testsrc2=size=320x180:rate=30:duration=4", "-c:v", "mpeg4", video],
                   check=True, timeout=20)
    project = root / "字幕测试"
    path = str(project)
    with mcp(exe, root, 60, mode="headless") as call:
        assert Path(call("concat_version")["dirs"]["data"]).resolve() == root / "portable"
        initial = call("project_create", name=project.name, location=str(root),
                       video=dict(width=320, height=180, rateNum=30, rateDen=1))
        video_id = call("media_import", path=path, file=str(video))["createdId"]
        call("clip_add", path=path, mediaId=video_id, trackId=initial["timeline"]["tracks"][-2]["id"], start=0)
        call("captions_add", path=path, captions=[dict(start=0, end=.5, text="原有标题")])
        call("project_save", path=path)
        base = call("timeline_read", path=path)
        saved = (project / "concat.json").read_bytes()
        rejects(apply_srt.apply_cues, call, path, [dict(start=3, end=5, text="超时")])
        # Run the CLI entrypoint in isolation. Only the transport is substituted.
        with patch.object(apply_srt, "mcp", return_value=nullcontext(call)) as client, \
                patch.object(sys, "argv", [apply_srt.__file__, *cmd[5:], "--exe", str(exe),
                                           "--apply", "--project", path]):
            apply_srt.main()
        client.assert_called_once_with(exe, project, 60, mode="window")
        result = call("timeline_read", path=path)
        old = {clip["id"] for clip in base["timeline"]["clips"]}
        ids = [clip["id"] for clip in result["timeline"]["clips"] if clip["id"] not in old]
        assert len(ids) == 2 and (project / "concat.json").read_bytes() == saved
        rejects(apply_srt.apply_cues, call, path, cues)
        assert result == call("timeline_read", path=path)
        print("PASS captions_add:", ids, "existing video/title retained, duplicate refused, no implicit save")
        undo = call("edit_undo", path=path)
        assert undo["timeline"] == base["timeline"] and undo["media"] == base["media"]
        redo = call("edit_redo", path=path)
        assert redo["timeline"] == result["timeline"]
        call("project_save", path=path)
        call("project_close", path=path, save=False)
        reopened = call("project_open", path=path)
        assert reopened["timeline"] == result["timeline"] and reopened["media"] == base["media"]
        print("PASS one undo, redo, explicit save, close and reopen; timeline and media equal")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        verify(Path(folder).resolve(), Path(sys.argv[1]).resolve())
