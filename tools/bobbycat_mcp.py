"""BobbyCat MCP over stdio, requiring an explicit local backend."""
from contextlib import contextmanager
import itertools
import json
import os
from pathlib import Path
import subprocess
import threading


@contextmanager
def mcp(exe, root, timeout, *, mode, raw=False):
    """Use a private server, or require the real window via its local discovery file."""
    if mode not in ("headless", "window") or timeout <= 0:
        raise ValueError("Expected headless/window and a positive timeout")
    exe, root = Path(exe).resolve(strict=True), Path(root).resolve(strict=True)
    env = dict(os.environ, CONCAT_MCP_MODE=mode)
    for key in ("CONCAT_API_ADDRESS", "CONCAT_API_TOKEN", "CONCAT_MCP_ROOTS"):
        env.pop(key, None)
    if mode == "headless":
        if os.pathsep in str(root):
            raise ValueError("MCP output root contains a path separator")
        env["CONCAT_MCP_ROOTS"] = str(root)
    with subprocess.Popen(
        [str(exe), "--mcp", mode], env=env, cwd=root, stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    ) as proc:
        ids = itertools.count(1)

        def rpc(method, params, notify=False):
            packet = dict(jsonrpc="2.0", method=method, params=params)
            if not notify:
                packet["id"] = next(ids)
            proc.stdin.write(json.dumps(packet).encode() + b"\n")
            proc.stdin.flush()
            while not notify:
                line = proc.stdout.readline()
                if not line:
                    raise RuntimeError(f"MCP closed during {method}")
                data = json.loads(line)
                if "id" not in data:
                    continue
                if data["id"] != packet["id"] or "error" in data:
                    raise RuntimeError(f"{method}: {str(data.get('error', 'wrong id'))[:400]}")
                return data["result"]

        def call(name, /, **args):
            result = rpc("tools/call", dict(name=name, arguments=args))
            if result.get("isError"):
                raise RuntimeError(f"{name}: {str(result.get('content'))[:400]}")
            return result if raw else result.get("structuredContent")

        watchdog = threading.Timer(timeout + 5, proc.kill)
        watchdog.start()
        try:
            rpc("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                                   clientInfo=dict(name="BobbyCat batch", version="1")))
            rpc("notifications/initialized", {}, True)
            info = call("concat_version")
            if raw:
                info = info["structuredContent"]
            if info["mcp"]["mode"] != mode:
                raise RuntimeError(f"Expected BobbyCat MCP in {mode} mode")
            if mode == "window" and "window.live" not in info.get("capabilities", []):
                raise RuntimeError("BobbyCat window does not support live project edits")
            yield call
        finally:
            try:
                proc.stdin.close()
                proc.wait(timeout=3)
            except (OSError, subprocess.TimeoutExpired):
                proc.kill()
                proc.wait()
            finally:
                watchdog.cancel()
                watchdog.join()
