"""Recompute the two frozen frame comparisons without modifying evidence."""
from pathlib import Path

import av
import numpy as np
from PIL import Image

root = Path('E:/MCPP/backup/BobbyCat-外部混合卡-20261124/evidence-20261125/frozen-supplement')
evidence = root / 'evidence'
print('root:', root)
print('method: zero-based coordinates; RGB int16; no crop or resize')
load = lambda path: np.asarray(Image.open(path).convert('RGB'), dtype=np.int16)
arrays = []
for name in ('valid-layered', 'b3-lighten-20261125'):
    folder = evidence / name
    preview = load(folder / 'preview-native.png')
    exported = load(folder / 'comparison/export-frame.png')
    error = np.abs(exported - preview)
    print(name, 'max', int(error.max()), 'mean', float(error.mean()))
    for y, x in np.argwhere(error.max(axis=2) == error.max()):
        print(' max point', (int(x), int(y)), 'preview', preview[y, x].tolist(), 'export', exported[y, x].tolist())
    with av.open(str(folder / 'export.mp4')) as container:
        frame = next(f for f in container.decode(video=0) if float(f.time) >= .5 - 1e-9)
        check = np.abs(frame.to_ndarray(format='rgb24').astype(np.int16) - exported)
        print(' video frame time', float(frame.time), 'decoded vs PNG max', int(check.max()), 'mean', float(check.mean()))
    arrays.append((preview, exported, error))

photo, light = arrays
gap = np.abs(light[2] - photo[2])
y, x, channel = np.unravel_index(gap.argmax(), gap.shape)
print('pixelwise error gap max', int(gap[y, x, channel]), 'x,y,RGB-channel', (int(x), int(y), int(channel)), 'mean', float(gap.mean()))
print('photo preview/export', photo[0][y, x].tolist(), photo[1][y, x].tolist())
print('light preview/export', light[0][y, x].tolist(), light[1][y, x].tolist())
for name in ('TEST-upper-colours.mp4', 'TEST-lower-colours.mp4'):
    path = root / 'fixtures/project-photocopy/assets' / name
    with av.open(str(path)) as container:
        frame = next(f for f in container.decode(video=0) if float(f.time) >= .5 - 1e-9)
        rgb = frame.to_ndarray(format='rgb24')
        print(path, 'time', float(frame.time), 'pts', frame.pts, 'format', frame.format.name,
              '(107,45)', rgb[45, 107].tolist(), '(108,44)', rgb[44, 108].tolist(),
              '(108,45)', rgb[45, 108].tolist(), 'row45 x104:112', rgb[45, 104:112].tolist())
