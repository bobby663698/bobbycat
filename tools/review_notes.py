"""Locate time-coded reviewer notes in a saved BobbyCat project and write a receipt."""
import argparse
import csv
import json
from pathlib import Path
import re
import sys

from bobbycat_mcp import mcp


TIME = re.compile(r"(\d{2,}):([0-5]\d):([0-5]\d)(?:[.,](\d{1,3}))?")


def parse_notes(rows):
    notes = []
    seen = set()
    for index, row in enumerate(rows, 2):
        note_id = (row.get("id") or "").strip()
        timestamp = (row.get("timecode") or "").strip()
        detail = (row.get("note") or "").strip()
        status = (row.get("status") or "open").strip().lower()
        resolution = (row.get("resolution") or "").strip()
        match = TIME.fullmatch(timestamp)
        if not note_id or note_id in seen or not detail or not match:
            raise ValueError(f"Row {index}: require a unique id, an HH:MM:SS timecode and a note.")
        if status not in {"open", "resolved", "declined"}:
            raise ValueError(f"Row {index}: incorrect status.")
        hours, minutes, seconds = map(int, match.groups()[:3])
        milliseconds = int((match[4] or "").ljust(3, "0"))
        position = hours * 3600 + minutes * 60 + seconds + milliseconds / 1000
        notes.append(dict(id=note_id, timecode=timestamp, seconds=position, note=detail, status=status, resolution=resolution))
        seen.add(note_id)
    if not notes:
        raise ValueError("The notes file is empty.")
    return notes


def place_notes(notes, timeline):
    tracks = {track["id"]: track for track in timeline["tracks"]}
    output = []
    for note in notes:
        position = note["seconds"]
        clips = [
            dict(id=clip["id"], track=clip["track"], start=clip["start"], end=clip["end"])
            for clip in timeline["clips"]
            if clip["start"] <= position < clip["end"]
            and not tracks.get(clip["track"], {}).get("hidden", False)
        ]
        location = "outside_timeline" if position >= timeline["duration"] else "clips" if clips else "gap"
        output.append(dict(note, location=location, clips=clips))
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("notes", type=Path, help="UTF-8 CSV: id,timecode,note,status")
    parser.add_argument("--project", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True, help="New JSON file")
    parser.add_argument("--previous", type=Path, help="Previous JSON receipt for status comparison")
    parser.add_argument("--exe", type=Path, default=Path(__file__).resolve().parents[1] / "bobbycat.exe")
    args = parser.parse_args()
    try:
        project = args.project.resolve(strict=True)
        if not (project / "concat.json").is_file():
            raise ValueError("Choose a saved BobbyCat project.")
        with args.notes.open(encoding="utf-8-sig", newline="") as source:
            reader = csv.DictReader(source)
            if not {"id", "timecode", "note"}.issubset(reader.fieldnames or ()):
                raise ValueError("CSV headers must include id,timecode,note. The status field is optional.")
            notes = parse_notes(reader)
        with mcp(args.exe, project, 45, mode="headless") as call:
            call("project_open", path=str(project))
            timeline = call("timeline_read", path=str(project))["timeline"]
        entries = place_notes(notes, timeline)
        if args.previous:
            with args.previous.open(encoding="utf-8-sig") as source:
                previous = json.load(source)
            if previous.get("project") != project.name:
                raise ValueError("Previous receipt belongs to a different project.")
            old_notes = {item["id"]: item for item in previous["notes"]}
            for entry in entries:
                old = old_notes.get(entry["id"])
                if old:
                    entry["previous_status"] = old["status"]
                    entry["previous_resolution"] = old.get("resolution", "")
        with args.report.open("x", encoding="utf-8") as report:
            json.dump(dict(project=project.name, timeline=timeline["id"], notes=entries), report,
                      ensure_ascii=False, indent=2)
            report.write("\n")
    except (OSError, ValueError, RuntimeError, KeyError) as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
