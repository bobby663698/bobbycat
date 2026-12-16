"""Check rendered media locally. Output one JSON report per file."""

import argparse
from array import array
import json
import math
from pathlib import Path
import re
import subprocess
import sys
from tempfile import NamedTemporaryFile


def run(exe, args, *, binary=False):
    return subprocess.run(
        [str(exe), *args], capture_output=True, text=not binary,
        encoding=None if binary else "utf-8", errors=None if binary else "replace",
        timeout=300, check=True,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )


def audit(path, ffmpeg, ffprobe):
    path = path.resolve(strict=True)
    if not path.is_file() or path.suffix.lower() not in {".mp4", ".mov", ".mkv", ".webm"}:
        raise ValueError("请选择本地 MP4、MOV、MKV 或 WebM 文件")
    muxer = "matroska" if path.suffix.lower() in {".mkv", ".webm"} else "mov"
    source = ["-protocol_whitelist", "file,pipe", "-f", muxer]
    if muxer == "mov":
        source += ["-enable_drefs", "0"]
    source += ["-i", str(path)]
    metadata = json.loads(run(ffprobe, ["-v", "error", *source, "-show_entries",
        "format=duration:stream=codec_type,width,height", "-of", "json"]).stdout)
    duration = float(metadata["format"]["duration"])
    if not math.isfinite(duration) or duration <= 0:
        raise ValueError("导出时长无效")
    streams = metadata["streams"]
    video = next((s for s in streams if s["codec_type"] == "video"), None)
    audio = any(s["codec_type"] == "audio" for s in streams)
    args = ["-hide_banner", "-nostdin", "-nostats", "-xerror", *source]
    if video:
        args += ["-map", "0:V:0", "-vf", "blackdetect=d=0.25:pix_th=0.10:pic_th=0.98"]
    if audio:
        args += ["-map", "0:a:0", "-af", "silencedetect=n=-45dB:d=0.5,volumedetect"]
    if not video and not audio:
        raise ValueError("文件中没有音视频轨")
    # Count decoded video frames in the same pass as both filters.
    decoded = run(ffmpeg, [*args, "-progress", "pipe:1", "-f", "null", "-"])
    frames = re.findall(r"^frame=\s*(\d+)$", decoded.stdout, re.M)
    if "progress=end" not in decoded.stdout or (video and (not frames or int(frames[-1]) == 0)):
        raise ValueError("未完整解码视频画面")
    log = decoded.stderr
    number = r"([-+]?\d+(?:\.\d+)?(?:e[-+]?\d+)?)"
    black = [[float(a), float(b)] for a, b in
             re.findall(r"black_start:" + number + r"\s+black_end:" + number, log)]
    silence = []
    start = None
    for kind, time in re.findall(r"silence_(start|end):\s*" + number, log):
        if kind == "start":
            start = float(time)
        elif start is not None:
            silence.append([start, min(float(time), duration)])
            start = None
    if start is not None:
        silence.append([start, duration])
    if audio and not re.search(r"n_samples:\s*[1-9]\d*", log):
        raise ValueError("音轨存在，但未解码出音频采样")
    level = re.search(r"max_volume:\s*" + number + r" dB", log)
    if audio and not level:
        raise ValueError("未取得音频峰值")
    return dict(file=str(path), duration=duration, video=video, audio=audio,
                decoded_frames=int(frames[-1]) if frames else 0,
                black_seconds=black, silence_seconds=silence,
                peak_dbfs=float(level[1]) if level else None)


def beat_candidates(path, ffmpeg):
    path = path.resolve(strict=True)
    formats = {".wav": "wav", ".ogg": "ogg", ".mp3": "mp3", ".flac": "flac"}
    if not path.is_file() or path.suffix.lower() not in formats:
        raise ValueError("节拍分析支持本地 WAV、OGG、MP3 和 FLAC")
    raw = run(ffmpeg, ["-nostdin", "-v", "error", "-protocol_whitelist", "file,pipe",
        "-f", formats[path.suffix.lower()], "-i", str(path), "-t", "120",
        "-map", "0:a:0", "-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1"],
        binary=True).stdout
    samples = array("h", raw)
    hop = 160
    envelope = [sum(abs(x) for x in samples[i:i + hop]) / hop
                for i in range(0, len(samples) - hop + 1, hop)]
    rise = [0.0] + [max(0, b - a) for a, b in zip(envelope, envelope[1:])]
    maximum = max(rise)
    hits = []
    for i in range(1, len(rise) - 1):
        history = rise[max(0, i - 20):i]
        threshold = max(maximum * 0.10, 3 * sum(history) / len(history), 20)
        if rise[i] >= threshold and rise[i] >= max(rise[i - 1], rise[i + 1]):
            if not hits or i - hits[-1] >= 10:
                hits.append(i)
    return dict(file=str(path), analyzed_seconds=len(samples) / 8000,
                onset_candidates_seconds=[round(i / 50, 2) for i in hits])


def review_job(status, expected_path, *, expected_job=None, ffmpeg="ffmpeg", ffprobe="ffprobe"):
    """Pass the unwrapped export_wait result and the original export_start destination.
    Poll running jobs again. Review a terminal job once and retain the returned receipt.
    """
    expected = Path(expected_path)
    receipt = dict(file=str(expected), verdict="failed", issues=[])
    if not isinstance(status, dict):
        return dict(receipt, error="无效导出回执")
    job, state = status.get("job"), status.get("state")
    receipt.update(job=job, state=state)
    if not isinstance(job, str) or not job or (expected_job is not None and job != expected_job):
        return dict(receipt, error="导出任务编号不匹配")
    if state == "running":
        return dict(receipt, verdict="pending")
    if state != "done" or status.get("error"):
        return dict(receipt, error=status.get("error") or "导出未完成")
    output = status.get("output")
    if not isinstance(output, str) or not output or Path(output).absolute() != expected.absolute():
        return dict(receipt, error="导出路径不匹配")
    return dict(review_file(expected, ffmpeg, ffprobe, status), job=job, state=state)


def timecode(seconds):
    milliseconds = round(seconds * 1000)
    hours, remainder = divmod(milliseconds, 3_600_000)
    minutes, remainder = divmod(remainder, 60_000)
    whole_seconds, fraction = divmod(remainder, 1000)
    return f"{hours:02}:{minutes:02}:{whole_seconds:02}.{fraction:03}"


def review_file(expected, ffmpeg, ffprobe, status=None):
    receipt = dict(file=str(expected), verdict="failed", issues=[])
    try:
        before = expected.stat()
        result = audit(expected, ffmpeg, ffprobe)
        after = expected.stat()
        if (before.st_ino != after.st_ino or before.st_size != after.st_size
                or before.st_mtime_ns != after.st_mtime_ns):
            return dict(receipt, error="质检期间文件已变化")
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        return dict(receipt, error=str(exc))
    issues = receipt["issues"]
    if not result["video"]:
        issues.append(dict(code="missing_video"))
    elif status and any(
        status.get(k) is not None and result["video"].get(k) != status[k]
        for k in ("width", "height")
    ):
        issues.append(dict(code="size_mismatch"))
    if not result["audio"]:
        issues.append(dict(code="missing_audio"))
    failed = bool(issues)
    for key, code in (("black_seconds", "black"), ("silence_seconds", "silence")):
        for start, end in result[key]:
            issues.append(dict(code=code, start=start, end=end,
                               start_timecode=timecode(start), end_timecode=timecode(end)))
    peak = result["peak_dbfs"]
    if peak is not None and (peak >= 0 or peak <= -45):
        issues.append(dict(code="peak_at_limit" if peak >= 0 else "quiet", peak_dbfs=peak))
    return dict(receipt, **result, verdict="failed" if failed else "review" if issues else "passed")


def write_report(path, reports):
    """Atomically replace only an explicitly named JSONL receipt, never the movie."""
    if path.suffix.lower() != ".jsonl":
        raise ValueError("报告路径应以 .jsonl 结尾")
    tmp = NamedTemporaryFile("w", encoding="utf-8", dir=path.parent, delete=False)
    name = Path(tmp.name)
    try:
        with tmp:
            tmp.writelines(line + "\n" for line in reports)
        name.replace(path)
    finally:
        name.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, epilog=(
        "Exit codes: 0 passed, 1 needs review, 2 invalid invocation, 3 failed, 4 still running. "
        "Review flags: black >=0.25s, silence >=0.5s, peak at 0 dBFS or <=-45 dBFS."
    ))
    parser.add_argument("files", nargs="+", type=Path)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    parser.add_argument("--report", type=Path, help="Save UTF-8 JSONL receipts")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--beats", action="store_true", help="Report candidate beat times for audio files")
    mode.add_argument("--job", help="Expected job id. Read export_wait JSON from stdin for one output")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    if args.report and any(args.report.resolve() == path.resolve() for path in args.files):
        parser.error("--report must not replace an input file")
    status = None
    if args.job is not None:
        if len(args.files) != 1:
            parser.error("--job requires exactly one output path")
        try:
            status = json.load(sys.stdin.buffer)
        except ValueError:
            status = None
    exits = {"passed": 0, "review": 1, "pending": 4, "failed": 3}
    lines = []
    code = 0
    for path in dict.fromkeys(args.files):
        if args.beats:
            try:
                report = beat_candidates(path, args.ffmpeg)
            except (OSError, ValueError, subprocess.SubprocessError) as exc:
                report = dict(file=str(path), verdict="failed", error=str(exc))
        elif args.job is not None:
            report = review_job(status, path, expected_job=args.job,
                                ffmpeg=args.ffmpeg, ffprobe=args.ffprobe)
        else:
            report = review_file(path, args.ffmpeg, args.ffprobe)
        code = max(code, exits[report.get("verdict", "passed")])
        line = json.dumps(report, ensure_ascii=False)
        print(line)
        lines.append(line)
    if args.report:
        try:
            write_report(args.report, lines)
        except (OSError, ValueError) as exc:
            print(str(exc), file=sys.stderr)
            return 3
    return code


if __name__ == "__main__":
    raise SystemExit(main())
