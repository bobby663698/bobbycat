"""Offline synthetic export checks. Requires ffmpeg and ffprobe on PATH."""

import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import review_export as qc


class ExportReview(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.root = Path(tmp.name)
        cls.good = cls.root / "有声.mp4"
        cls.dark = cls.root / "dark.mp4"
        cls.mute = cls.root / "video-only.mp4"
        cls.sound = cls.root / "audio-only.mp4"
        for path, color, audio in (
            (cls.good, "blue", "sine"),
            (cls.dark, "black", "anullsrc"),
            (cls.mute, "red", None),
            (cls.sound, None, "sine"),
        ):
            args = ["ffmpeg", "-v", "error", "-nostdin"]
            if color:
                args += ["-f", "lavfi", "-i", f"color=c={color}:s=96x64:r=24"]
            if audio:
                args += ["-f", "lavfi", "-i", audio]
            subprocess.run([*args, "-t", "1", "-c:v", "mpeg4", "-c:a", "aac", str(path)],
                           timeout=20, check=True)
        cls.done = dict(state="done", job="j1", output=str(cls.good), width=96, height=64)

    def cli(self, *args, status=None):
        return subprocess.run(
            [sys.executable, "-B", "-X", "utf8", qc.__file__, *map(str, args)],
            input=json.dumps(status), text=True, encoding="utf-8", capture_output=True, timeout=30)

    def test_done_persists_and_decodes_once(self):
        out = self.root / "receipt.jsonl"
        result = self.cli("--job", "j1", "--report", out, self.good, status=self.done)
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        receipt = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(receipt, json.loads(result.stdout))
        self.assertEqual(receipt["decoded_frames"], 24)
        self.assertEqual(receipt["verdict"], "passed")
        with patch.object(qc, "run", wraps=qc.run) as run:
            qc.review_job(self.done, self.good)
            self.assertEqual([c.args[0] for c in run.call_args_list], ["ffprobe", "ffmpeg"])

    def test_nonterminal_and_wrong_output_never_touch_a_stale_movie(self):
        with patch.object(qc, "audit", side_effect=AssertionError):
            self.assertEqual(qc.review_job(self.done, self.dark)["verdict"], "failed")
            self.assertEqual(qc.review_job(self.done, self.good, expected_job="j2")["verdict"], "failed")
            for state in ("cancelled", "failed", "running"):
                receipt = qc.review_job(dict(self.done, state=state), self.good)
                self.assertEqual(receipt["verdict"], "pending" if state == "running" else "failed")
        result = self.cli("--job", "j1", self.good, status=dict(self.done, state="running"))
        self.assertEqual(result.returncode, 4)

    def test_detects_black_and_silence_with_timestamps(self):
        result = self.cli(self.dark)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual(receipt["verdict"], "review")
        issues = {issue["code"]: issue for issue in receipt["issues"]}
        for code in ("black", "silence"):
            self.assertAlmostEqual(issues[code]["start"], 0, places=2)
            self.assertGreater(issues[code]["end"], 0.8)

    def test_missing_streams_and_bad_files_do_not_stop_other_outputs(self):
        bad = self.root / "bad.mp4"
        bad.write_bytes(b"bad")
        result = self.cli(self.mute, self.sound, bad, self.good, self.good)
        self.assertEqual(result.returncode, 3)
        records = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertEqual([r["verdict"] for r in records], ["failed"] * 3 + ["passed"])
        self.assertEqual(records[0]["issues"][0]["code"], "missing_audio")
        self.assertEqual(records[1]["issues"][0]["code"], "missing_video")
        self.assertIn("error", records[2])

    def test_missing_measurements_and_invalid_status_fail_closed(self):
        with patch.object(qc, "run") as run:
            info = {"format": {"duration": 1}, "streams": [
                {"codec_type": "video", "width": 96, "height": 64}, {"codec_type": "audio"}]}
            for frames in (0, 24):
                run.side_effect = [
                    subprocess.CompletedProcess([], 0, stdout=json.dumps(info)),
                    subprocess.CompletedProcess([], 0, stdout=f"frame={frames}\nprogress=end\n",
                                                stderr="n_samples: 100"),
                ]
                self.assertEqual(qc.review_job(self.done, self.good)["verdict"], "failed")
        result = self.cli("--job", "j1", self.good, status=None)
        self.assertEqual(result.returncode, 3)

    def test_wrong_dimensions_and_unwritable_report_fail(self):
        receipt = qc.review_job(dict(self.done, width=120), self.good)
        self.assertEqual(receipt["verdict"], "failed")
        self.assertEqual(receipt["issues"][0]["code"], "size_mismatch")
        before = self.good.read_bytes()
        self.assertEqual(self.cli("--report", self.good, self.good).returncode, 2)
        missing = self.root / "missing" / "receipt.jsonl"
        self.assertEqual(self.cli("--report", missing, self.good).returncode, 3)
        self.assertEqual(self.good.read_bytes(), before)


if __name__ == "__main__":
    unittest.main()
