"""将 UTF-8 SRT 的指定时间段加到 BobbyCat 当前工程。默认只打印预览。
例：python apply_srt.py 台词.srt --start 2 --end 14 --project E:/作品/样片 --apply
区间以工程时间线秒数计，左闭右开。跨边界的字幕截短，不移动文字或重新计算倍速。
"""
import argparse
from collections import Counter
import json
import math
from pathlib import Path
import re

from bobbycat_mcp import mcp


def timestamp(value):
    m = re.fullmatch(r"([0-9]+):([0-5]?[0-9]):([0-5]?[0-9])[,.]([0-9]{1,3})", value)
    if not m:
        raise ValueError(f"无效时间码 {value!r}")
    h, minutes, sec, frac = m.groups()
    return 3600 * int(h) + 60 * int(minutes) + int(sec) + int(frac.ljust(3, "0")) / 1000


def select_cues(source, start, end):
    if not (math.isfinite(end) and 0 <= start < end):
        raise ValueError("请指定有效的时间段，结束秒数必须大于起始秒数")
    source = source.removeprefix("\ufeff").replace("\r\n", "\n").replace("\r", "\n")
    cues = []
    for number, block in enumerate(re.split(r"\n(?:[ \t]*\n)+", source.strip()), 1):
        lines = block.split("\n")
        if lines[0].strip().isdigit():
            lines.pop(0)
        if len(lines) < 2 or lines[0].count("-->") != 1:
            raise ValueError(f"第 {number} 段缺少时间码或正文")
        left, right = lines[0].split("-->")
        a = timestamp(left.strip())
        b = timestamp(right.strip().partition(" ")[0])
        text = "\n".join(line.rstrip() for line in lines[1:])
        if a >= b or not text.strip() or "\0" in text or "-->" in text:
            raise ValueError(f"第 {number} 段时间倒置、空白或段间缺少空行")
        if b > start and a < end:
            cues.append(dict(start=max(a, start), end=min(b, end), text=text))
    if not cues:
        raise ValueError("范围内没有字幕")
    return cues


def cue_key(cue):
    # timeline_read reports seconds to four decimal places.
    return round(cue["start"], 4), round(cue["end"], 4), cue["text"]


def apply_cues(call, path, cues):
    before = call("timeline_read", path=path)["timeline"]
    expected = Counter(map(cue_key, cues))
    existing = {c["id"]: c for c in before["clips"]}
    if max(c["end"] for c in cues) > before["duration"]:
        raise ValueError("字幕超出工程时长，请核对范围与时间线位置")
    if len(expected) != len(cues) or any(
        "text" in c and cue_key(c) in expected for c in existing.values()
    ):
        raise ValueError("存在同时间、同文字的重复字幕，未修改工程")
    # Never retry this non-idempotent command or undo another user's edit.
    try:
        call("captions_add", path=path, captions=cues)
        after = call("timeline_read", path=path)["timeline"]
        current = {c["id"]: c for c in after["clips"]}
        added = [c for key, c in current.items() if key not in existing]
        if (before["id"] != after["id"] or any(current.get(i) != c for i, c in existing.items())
                or Counter(map(cue_key, added)) != expected):
            raise RuntimeError("时间线或字幕与预期不一致")
    except (RuntimeError, KeyError, OSError, ValueError, TypeError) as error:
        raise RuntimeError(f"未能确认上轨结果，请先检查工程，勿重复提交。{error}") from error
    return [c["id"] for c in added]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("srt", type=Path)
    parser.add_argument("--start", type=float, required=True)
    parser.add_argument("--end", type=float, required=True)
    parser.add_argument("--apply", action="store_true", help="在已打开工程中一次性上轨，可撤销，不自动保存")
    parser.add_argument("--project", type=Path, help="已打开的 BobbyCat 工程目录")
    parser.add_argument("--exe", type=Path, default=Path(__file__).resolve().parents[1] / "bobbycat.exe")
    args = parser.parse_args()
    try:
        cues = select_cues(args.srt.read_text(encoding="utf-8-sig"), args.start, args.end)
        if not args.apply:
            print(json.dumps({"mode": "preview", "captions": cues}, ensure_ascii=False, indent=2))
            return
        if not args.project or not (args.project / "concat.json").is_file():
            parser.error("--apply 需要用 --project 指定已打开的工程目录")
        project = args.project.resolve()
        with mcp(args.exe.resolve(strict=True), project, 60, mode="window") as call:
            ids = apply_cues(call, str(project), cues)
        print(json.dumps({"mode": "applied", "clips": ids}, ensure_ascii=False))
    except (OSError, ValueError, RuntimeError, OverflowError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
