#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 BobbyCat contributors
"""Check the tool count exported by the staged BobbyCat executable."""
import argparse
import json
from pathlib import Path
import subprocess
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("expected", type=int)
    args = parser.parse_args()
    try:
        result = subprocess.run(
            [str(args.exe.resolve()), "--mcp", "window", "--schema"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, check=True, timeout=60,
        )
        schema = json.loads(result.stdout)
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        sys.exit(f"Cannot read MCP window schema: {error}")

    tools = schema.get("tools") if isinstance(schema, dict) else None
    if not isinstance(tools, list):
        sys.exit("Expected a tools array in the MCP window schema")
    names = [tool.get("name") for tool in tools if isinstance(tool, dict)]
    if len(names) != len(tools) or not all(isinstance(n, str) and n.strip() for n in names):
        sys.exit("Invalid tool entry in the MCP window schema")
    if len(set(names)) != len(names):
        sys.exit("Duplicate tool name in the MCP window schema")
    print(len(tools))
    if len(tools) != args.expected:
        sys.exit(f"Expected {args.expected} tools, got {len(tools)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
