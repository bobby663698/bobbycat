# 混合卡 b-3：最大误差复核

冻结证据目录：`E:/MCPP/backup/BobbyCat-外部混合卡-20261124/evidence-20261125/frozen-supplement/`。本次只读取其中的素材和证据，不修改原始文件。

## 输入

- 外部 Photocopy 的预览及导出帧：`evidence/valid-layered/preview-native.png`、`evidence/valid-layered/comparison/export-frame.png`；导出视频 `evidence/valid-layered/export.mp4`。
- 内置 Lighten 的预览及导出帧：`evidence/b3-lighten-20261125/preview-native.png`、`evidence/b3-lighten-20261125/comparison/export-frame.png`；导出视频 `evidence/b3-lighten-20261125/export.mp4`。
- 素材：`fixtures/project-photocopy/assets/TEST-upper-colours.mp4`、`TEST-lower-colours.mp4`。
- 原始记录：`evidence/max-point-details-20261125.json`；方法为 320×180 RGB、无缩放裁切、0.5 秒帧、0 起点 (x,y)。

## 实测

| 对比 | 全图最大通道绝对差 | 全部 RGB 通道平均绝对差 | 最大点 |
|---|---:|---:|---|
| Photocopy 导出帧与其预览 | 24 | 1.3370833333333334 | (108,45)、(109,45)、(108,134) |
| Lighten 导出帧与其预览 | 40 | 1.3922974537037036 | (107,45) |

**16 = 40 − 24，是两个不同画面中全局最大差的算术差，不是某个像素上的误差。** 因两种混合模式画面不同，不能仅凭这个数字判定外卡有无额外误差，也不能要求它对应唯一像素或 tile。

实际再将两张逐像素逐通道**绝对误差图**相减，最大差是 25，位置 (108,44)、R 通道，全图平均差 0.7837557870370371。此处 Photocopy 的预览/导出 RGB 为 `[162,161,212]` / `[169,155,225]`，Lighten 为 `[246,207,255]` / `[214,218,241]`。这项分析不同于原来的“全局最大值相减”，不能混作同一指标。

Lighten 最大点 (107,45) 在源帧的前景 RGB 为 `[126,207,159]`、背景 RGB 为 `[160,63,205]`。同一行前景 x=105 为 `[223,95,111]`，x=106 跳为 `[126,207,159]`；两张误差图差异最大点 (108,44) 的背景 RGB 是 `[246,149,255]`，其下一行 (108,45) 是 `[160,63,205]`。这些点靠近颜色边界，但尚不能证明具体原因。以上源 RGB 是 PyAV 默认 rgb24 解码值，不是已证明的渲染器线性输入。

两份 MP4 分别以 PyAV 默认 rgb24 解码至 `frame.time=0.5`，与各自已保存导出 PNG 逐像素比较，**max=0、mean=0.0**。这排除了冻结 PNG 与对应 MP4 解码帧不一致；未排除编码、色度采样、矩阵转换或渲染路径各自造成的差异。

## 可运行复算命令（Windows PowerShell）

该机器实测 Python 与依赖：`E:/MCPP/work/install-20261113-01/runtime/.venv/Scripts/python.exe`，PyAV 18.1.0，附 NumPy 和 Pillow。只打印结果：

```powershell
$code = @'
import av
import numpy as np
from PIL import Image
from pathlib import Path

root = Path('E:/MCPP/backup/BobbyCat-外部混合卡-20261124/evidence-20261125/frozen-supplement')
evidence = root / 'evidence'
load = lambda path: np.asarray(Image.open(path).convert('RGB'), dtype=np.int16)
arrays = []
for name in ('valid-layered', 'b3-lighten-20261125'):
    folder = evidence / name
    preview = load(folder / 'preview-native.png')
    exported = load(folder / 'comparison/export-frame.png')
    error = np.abs(exported - preview)
    print(name, 'max', int(error.max()), 'mean', float(error.mean()))
    for y, x in np.argwhere(error.max(axis=2) == error.max()):
        print(' max point', (int(x), int(y)), 'preview', preview[y,x].tolist(), 'export', exported[y,x].tolist())
    with av.open(str(folder / 'export.mp4')) as container:
        frame = next(f for f in container.decode(video=0) if float(f.time) >= .5 - 1e-9)
        check = np.abs(frame.to_ndarray(format='rgb24').astype(np.int16) - exported)
        print(' video frame time', float(frame.time), 'decoded vs PNG max', int(check.max()), 'mean', float(check.mean()))
    arrays.append((preview, exported, error))

photo, light = arrays
gap = np.abs(light[2] - photo[2])
y, x, channel = np.unravel_index(gap.argmax(), gap.shape)
print('pixelwise error gap max', int(gap[y,x,channel]), 'x,y,RGB-channel', (int(x),int(y),int(channel)), 'mean', float(gap.mean()))
print('photo preview/export', photo[0][y,x].tolist(), photo[1][y,x].tolist())
print('light preview/export', light[0][y,x].tolist(), light[1][y,x].tolist())

for name in ('TEST-upper-colours.mp4','TEST-lower-colours.mp4'):
    with av.open(str(root / 'fixtures/project-photocopy/assets' / name)) as container:
        frame = next(f for f in container.decode(video=0) if float(f.time) >= .5 - 1e-9)
        rgb = frame.to_ndarray(format='rgb24')
        print(name, 'time', float(frame.time), 'pts', frame.pts, 'format', frame.format.name,
              '(107,45)', rgb[45,107].tolist(), '(108,44)', rgb[44,108].tolist(),
              '(108,45)', rgb[45,108].tolist(), 'row45 x104:112', rgb[45,104:112].tolist())
'@
& 'E:\MCPP\work\install-20261113-01\runtime\.venv\Scripts\python.exe' -c $code
```

## 尚缺的数据与结论边界

1. 固定同一解码器、色彩标签、采样设置和时间戳，保存两模式各自编码前输出 buffer 与编码后解码 buffer，并记录 GPU 格式、range、matrix、transfer、primaries、像素格式和色度位置。
2. 对 (107,45)、(108,44)、(108,45) 和邻域，保存前景/背景原始采样、线性化后的 shader 输入、shader 结果及合成后编码输入；注明 tile 定义与布局。目前没有可证明 tile 所属的记录。
3. 再用相同 buffer 做无损或原始输出与 H.264 420 对照，逐阶段量化误差，才能判断采样、色彩转换、编码、异常像素或公式。当前数据不足以唯一归因，**保持公式原样**。
