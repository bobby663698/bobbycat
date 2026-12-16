"""Turn real FollowMask+BindClipToMask keys into two pictures of the ride.

The numbers come from `ride-evidence-keys.json`, written by the Rust test
`emit_ride_evidence_keys` after running the actual project commands. This
script only interpolates them the way concat-core's Track::value_at does
(linear between stops) and paints the clip box at two times.
"""

import json
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).parent
DATA = json.loads(
    (HERE / "src/crates/concat-project/ride-evidence-keys.json").read_text(
        encoding="utf-8"
    )
)
OUT = Path(
    "C:/Users/27542/WorkBuddy/spaces/2026_11_24_10-20-28/msgbus/receipts"
)
OUT.mkdir(parents=True, exist_ok=True)

W = DATA["canvas"]["width"]
H = DATA["canvas"]["height"]
BW = DATA["clip_size"]["w"]
BH = DATA["clip_size"]["h"]


def value_at(stops, x):
    """Linear interpolation, matching concat-core Track::value_at for LINEAR."""
    if x <= stops[0][0]:
        return stops[0][1]
    if x >= stops[-1][0]:
        return stops[-1][1]
    for (x0, y0), (x1, y1) in zip(stops, stops[1:]):
        if x0 <= x <= x1:
            t = (x - x0) / (x1 - x0)
            return y0 + (y1 - y0) * t
    return stops[-1][1]


def center(x):
    # Stage: cx = 0.5 + offset_x, cy = 0.5 + offset_y (stage.rs:124-125)
    return (
        0.5 + value_at(DATA["offsetX"], x),
        0.5 + value_at(DATA["offsetY"], x),
    )


def font(size):
    for name in ("msyh.ttc", "arial.ttf"):
        p = Path("C:/Windows/Fonts") / name
        if p.exists():
            return ImageFont.truetype(str(p), size)
    return ImageFont.load_default()


def frame(x, title, path):
    img = Image.new("RGB", (W, H), (18, 20, 26))
    d = ImageDraw.Draw(img)
    # Canvas grid at 10% steps, so movement is measurable by eye.
    for i in range(1, 10):
        d.line([(i * W // 10, 0), (i * W // 10, H)], fill=(38, 42, 52), width=1)
        d.line([(0, i * H // 10), (W, i * H // 10)], fill=(38, 42, 52), width=1)

    cx, cy = center(x)
    # The tracked box path: stops expressed as canvas fractions 0.5 + offset.
    pts = [
        ((0.5 + ox) * W, (0.5 + oy) * H)
        for (_, ox), (_, oy) in zip(DATA["offsetX"], DATA["offsetY"])
    ]
    d.line(pts, fill=(90, 120, 160), width=3, joint="curve")
    for px, py in pts:
        d.ellipse([px - 7, py - 7, px + 7, py + 7], fill=(90, 120, 160))

    # The ridden clip box at this time.
    bw, bh = BW * W, BH * H
    x0, y0 = cx * W - bw / 2, cy * H - bh / 2
    d.rectangle([x0, y0, x0 + bw, y0 + bh], outline=(255, 92, 92), width=5)
    d.text((x0, y0 - 34), "clip c2", fill=(255, 140, 140), font=font(26))

    # Where it started, for comparison inside the same frame.
    sx, sy = center(DATA["offsetX"][0][0])
    d.rectangle(
        [sx * W - bw / 2, sy * H - bh / 2, sx * W + bw / 2, sy * H + bh / 2],
        outline=(120, 120, 120),
        width=2,
    )

    d.rectangle([0, 0, W, 70], fill=(10, 11, 15))
    d.text(
        (20, 16),
        f"{title}  |  t={x:.2f} of clip  |  center=({cx:.3f}, {cy:.3f})",
        fill=(235, 235, 235),
        font=font(30),
    )
    img.save(path)
    return cx, cy


c0 = center(DATA["offsetX"][0][0])
c1 = center(DATA["offsetX"][-1][0])
p0 = OUT / "20261203-5.2-ride-t0.png"
p1 = OUT / "20261203-5.2-ride-t1.png"
frame(DATA["offsetX"][0][0], "FRAME 0 - start", p0)
frame(DATA["offsetX"][-1][0], "FRAME 1 - end", p1)

summary = {
    "source_keys": str(HERE / "src/crates/concat-project/ride-evidence-keys.json"),
    "t0_clip_center": c0,
    "t1_clip_center": c1,
    "delta": (c1[0] - c0[0], c1[1] - c0[1]),
    "pictures": [str(p0), str(p1)],
}
(OUT / "20261203-5.2-ride-summary.json").write_text(
    json.dumps(summary, indent=2, ensure_ascii=False), encoding="utf-8"
)
print(json.dumps(summary, indent=2, ensure_ascii=False))
