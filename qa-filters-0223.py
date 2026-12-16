import json, os, subprocess, threading, queue
from PIL import Image, ImageStat

EXE = r"E:/bobbycat/Codex工作区/qa-0223-cleaninstall/bobbycat.exe"
W = r"E:/bobbycat/Codex工作区/qa-0223-filters"
P = W + "/proj3"
FF = r"C:/Users/27542/deps/ffmpeg-extract/ffmpeg-n8.1.3-9-g29e619e767-win64-lgpl-shared-8.1/bin/ffmpeg.exe"
SRC = W + "/src.mp4"

env = dict(os.environ, CONCAT_MCP_ROOTS=W)
p = subprocess.Popen([EXE, "--mcp", "headless"], cwd=os.path.dirname(EXE), env=env,
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
q = queue.Queue()
threading.Thread(target=lambda: [q.put(json.loads(l)) for l in p.stdout if l.strip()], daemon=True).start()
N = [1200]


def send(o):
    p.stdin.write((json.dumps(o) + "\n").encode()); p.stdin.flush()


def call(i, m, pa=None):
    send({"jsonrpc": "2.0", "id": i, "method": m, "params": pa or {}})
    while True:
        x = q.get(timeout=240)
        if x.get("id") == i:
            return x


def tool(n, a):
    N[0] += 1
    r = call(N[0], "tools/call", {"name": n, "arguments": a})
    c = r["result"]["content"][0]["text"]
    if r["result"].get("isError"):
        raise RuntimeError(f"{n}: {c[:160]}")
    return c


def view():
    return json.loads(tool("project_get", {"path": P}))["project"]


call(1, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                       "clientInfo": {"name": "qa", "version": "1"}})
send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

tool("project_create", {"location": W, "name": "proj3",
                        "video": {"width": 320, "height": 180, "rateNum": 30, "rateDen": 1}})
tool("media_import", {"path": P, "file": SRC})
v = view()
mid = v["media"][0]["id"]
tid = v["timelines"][0]["tracks"][0]["id"]
tool("edit_apply", {"path": P, "command": {"op": "addClip", "mediaId": mid, "trackId": tid,
                                          "at": 0.0, "start": 0.0, "end": 2.0}})
print("clips", len(view()["timelines"][0]["clips"]), flush=True)


def frame(tag):
    f = f"{W}/{tag}.png"
    tool("preview_frame", {"path": P, "time": 1.0, "output": f, "width": 320, "height": 180})
    return Image.open(f).convert("RGB")


def stats(im):
    s = ImageStat.Stat(im.convert("L"))
    return round(s.mean[0], 1), round(s.stddev[0], 1)


base = frame("f-base")
print("base mean/std", stats(base), flush=True)

tool("effect_layer_add", {"path": P, "effectId": "frei0r.invert0r", "name": "inv",
                          "start": 0.0, "duration": 2.0})
inv = frame("f-inv")
pa, pb = list(base.getdata()), list(inv.getdata())
ratio = sum(1 for x, y in zip(pa, pb) if all(abs((255 - x[i]) - y[i]) <= 3 for i in range(3))) / len(pa)
print("invert pixel ratio", round(ratio, 4), flush=True)
tool("edit_undo", {"path": P})

for tag, eid, pname, val in [("b-hi", "frei0r.brightness", "Brightness", 0.9),
                             ("b-lo", "frei0r.brightness", "Brightness", 0.1),
                             ("c-hi", "frei0r.contrast0r", "Contrast", 0.9),
                             ("c-lo", "frei0r.contrast0r", "Contrast", 0.1)]:
    try:
        tool("effect_layer_add", {"path": P, "effectId": eid, "name": tag,
                                  "start": 0.0, "duration": 2.0, "params": {pname: val}})
        print(tag, val, stats(frame("f-" + tag)), flush=True)
        tool("edit_undo", {"path": P})
    except Exception as e:
        print(tag, "ERR", str(e)[:120], flush=True)

tool("effect_layer_add", {"path": P, "effectId": "frei0r.invert0r", "name": "inv-out",
                          "start": 0.0, "duration": 2.0})
out = f"{W}/proj3-invert.mp4"
job = json.loads(tool("export_start", {"path": P, "output": out, "crf": 23, "codec": "h264"}))
jid = job.get("job") or job.get("id")
st = json.loads(tool("export_wait", {"job": jid, "timeoutSeconds": 300}))
print("export", st.get("state"), st.get("bytes") or st.get("size"), flush=True)
if st.get("state") == "done":
    fr = f"{W}/proj3-export.png"
    subprocess.run([FF, "-y", "-v", "error", "-ss", "1.0", "-i", out, "-frames:v", "1", fr], check=True)
    print("export frame mean/std", stats(Image.open(fr).convert("RGB")), flush=True)
    print("export bytes", os.path.getsize(out), flush=True)
p.stdin.close()
print("DONE", flush=True)
