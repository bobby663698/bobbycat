#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 BobbyCat contributors
"""Reject browser dependencies in the Rust workspace and Windows bundle."""
import argparse
from pathlib import Path
import subprocess
import sys
import tomllib

SRC = Path(__file__).resolve().parents[1] / "src"
FORBIDDEN = {"wry", "wry-builder", "webview2-com", "tao", "electron", "cef"}
BROWSER_FILES = {"webview2loader.dll", "libcef.dll", "msedgewebview2.exe", "chrome.exe", "node.exe"}


def check_packages(source: str, names: list[str]) -> None:
    if not names:
        sys.exit(f"{source}: no packages found")
    found = {name.lower().replace("_", "-") for name in names} & FORBIDDEN
    if found:
        sys.exit(f"{source}: forbidden dependencies: {', '.join(sorted(found))}")
    print(f"{source}: checked {len(names)} packages")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", type=Path, help="also check all files staged for Windows")
    args = parser.parse_args()
    with (SRC / "Cargo.lock").open("rb") as stream:
        lock = tomllib.load(stream)
    check_packages("Cargo.lock", [p["name"] for p in lock["package"]])

    try:
        tree = subprocess.run(
            ["cargo", "tree", "-e", "normal", "--locked", "--workspace",
             "--manifest-path", str(SRC / "Cargo.toml"), "--prefix", "none", "--color", "never"],
            stdout=subprocess.PIPE, check=True, encoding="utf-8",
        )
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Cannot check cargo tree: {error}")
    check_packages("cargo tree -e normal", [
        line.split()[0] for line in tree.stdout.splitlines() if line.strip()
    ])

    if args.bundle is not None:
        if not (args.bundle / "bobbycat.exe").is_file():
            sys.exit(f"No bobbycat.exe in {args.bundle}")
        for path in args.bundle.rglob("*"):
            if path.name.lower() in BROWSER_FILES:
                sys.exit(f"Forbidden browser component: {path}")
        print(f"Checked Windows bundle: {args.bundle}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
