# 混合卡 b-1：历史样本复算与色彩格式隔离实验

日期：2026-12-01。本次读取的是 2026-11-25 的归档证据，并未用最新 main 重新渲染。以下实验可复现该归档的现象，不能当成最新 main 的端到端验证或最终根因证明。

输入目录：`E:\MCPP\backup\BobbyCat-外部混合卡-20261124\evidence-20261125\frozen-supplement\evidence`。两路源素材为同级 `fixtures\project-photocopy\assets\TEST-upper-colours.mp4`（SHA256 `66d412726cab1c92c53a0c5d29025e9396a8eb8a3b300224ff07b244895de0a6`）和 `TEST-lower-colours.mp4`（SHA256 `8a3fb65e009d121071e2d674d7db0a8cbdc935b9c8475b276a9f8f0446d0ccaf`）。图像尺寸为 320×180，实验取 0.5 秒帧。两素材的颜色范围、矩阵、primaries 和传递函数在旧报告里均标作未指定；输出 H.264 文件标作 limited / BT.709。

工具：`E:\MCPP\backup\BobbyCat-issue-3-verification-20261125\ffmpeg-range-sdk\ffmpeg-n8.1.3-9-g29e619e767-win64-lgpl-shared-8.1\bin\ffmpeg.exe`；Python：`C:\Users\27542\.cache\codex-runtimes\codex-primary-runtime\dependencies\python\python.exe`，用 NumPy 和 Pillow 计算。脚本与实验 PNG 位于 `%TEMP%`，它们是临时文件，后续可能被系统清理。

## 1. 同一组平坦区复算

输入：`valid-layered\preview-native.png`、`valid-layered\comparison\export-frame.png`，以及 `normal-reference` 下同名两张 PNG。区块坐标来自 `b1-bias-20261125\b1-bias-analysis.json` 中 `groups.valid-layered.default_png.block_rows`，共 102 块、每块 16×16、共 26,112 像素；两组共用相同坐标。差值为 export 减 preview，RGB 通道顺序。

```powershell
& 'C:\Users\27542\.cache\codex-runtimes\codex-primary-runtime\dependencies\python\python.exe' "$env:TEMP\mcpp_b1_probe_20261201.py"
```

| 项目 | 平坦块 RGB 有符号均值 | 整帧 max | 整帧 MAE |
|---|---|---:|---:|
| Photocopy | [-0.9411764706, -1.7058823529, -0.8235294118] | 24 | 1.3370833333 |
| Normal | [-0.9975490196, -1.8848039216, -1.0] | 10 | 1.2851793981 |

该对照显示历史数据里两种模式均出现负偏置，不足以单独归因到混合卡公式。

## 2. 输出解码范围

```powershell
$ff = 'E:\MCPP\backup\BobbyCat-issue-3-verification-20261125\ffmpeg-range-sdk\ffmpeg-n8.1.3-9-g29e619e767-win64-lgpl-shared-8.1\bin\ffmpeg.exe'
$ev = 'E:\MCPP\backup\BobbyCat-外部混合卡-20261124\evidence-20261125\frozen-supplement\evidence'
& $ff -v error -ss 0.5 -i "$ev\valid-layered\export.mp4" -frames:v 1 -y "$env:TEMP\b1-default-20261201.png"
& $ff -v error -ss 0.5 -i "$ev\valid-layered\export.mp4" -vf 'scale=in_range=limited:out_range=full' -frames:v 1 -y "$env:TEMP\b1-explicit-20261201.png"
& 'C:\Users\27542\.cache\codex-runtimes\codex-primary-runtime\dependencies\python\python.exe' "$env:TEMP\mcpp_b1_range_20261201.py"
```

两种解码图逐像素相同：差异像素 0，最大通道差 0。两者对 `preview-native.png` 的整帧有符号均值均为 [-1.0283854167, -1.691875, -0.8528298611]，max 24、MAE 1.3370833333。此结果只表明该样本上手动指定这一范围转换没有改变解码结果。

## 3. 输出解码矩阵

沿用上面的 `$ff`、`$ev`：

```powershell
& $ff -v error -ss 0.5 -i "$ev\valid-layered\export.mp4" -vf 'scale=in_color_matrix=bt709:out_color_matrix=bt709:in_range=limited:out_range=full' -frames:v 1 -y "$env:TEMP\b1-709-20261201.png"
& $ff -v error -ss 0.5 -i "$ev\valid-layered\export.mp4" -vf 'scale=in_color_matrix=bt601:out_color_matrix=bt601:in_range=limited:out_range=full' -frames:v 1 -y "$env:TEMP\b1-601-20261201.png"
& 'C:\Users\27542\.cache\codex-runtimes\codex-primary-runtime\dependencies\python\python.exe' "$env:TEMP\mcpp_b1_colorspace_20261201.py"
```

对原预览图，BT.709 为 RGB 均值 [-1.0283854167, -1.691875, -0.8528298611]、max 24、MAE 1.3370833333；强制 BT.601 为 [-4.8390798611, -10.0188888889, -2.1724305556]、max 28、MAE 8.3707581019。强制 601 在该样本更差，不足以解释 709 剩余偏置。

## 4. 脱离编码器的 RGB/YUV 往返对照

输入原 `valid-layered\preview-native.png`，只改变中间采样格式；此受控实验没有运行 BobbyCat 渲染或视频编码器。

```powershell
& $ff -v error -i "$ev\valid-layered\preview-native.png" -vf 'scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24' -frames:v 1 -y "$env:TEMP\b1-420-roundtrip-20261201.png"
& $ff -v error -i "$ev\valid-layered\preview-native.png" -vf 'scale=out_color_matrix=bt709:out_range=tv,format=yuv444p,scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24' -frames:v 1 -y "$env:TEMP\b1-444-roundtrip-20261201.png"
& 'C:\Users\27542\.cache\codex-runtimes\codex-primary-runtime\dependencies\python\python.exe' "$env:TEMP\mcpp_b1_420_roundtrip_20261201.py"
& 'C:\Users\27542\.cache\codex-runtimes\codex-primary-runtime\dependencies\python\python.exe' "$env:TEMP\mcpp_b1_444_roundtrip_20261201.py"
```

| 中间格式 | 同一组 102 块的 RGB 有符号均值 | 平坦块 max | 平坦块 MAE | 整帧 max | 整帧 MAE |
|---|---|---:|---:|---:|---:|
| yuv420p | [-1.1764705882, -1.7647058824, -0.8235294118] | 2 | 1.2549019608 | 31 | 1.3652430556 |
| yuv444p | [-0.0588235294, -0.7058823529, 0.2352941176] | 1 | 0.4117647059 | 2 | 0.4223379630 |

在这一独立 swscale 实验里，4:2:0 往返足以产生与旧输出平坦块方向和量级接近的偏置，且 4:4:4 结果不同。这是排查线索，不证明实际产品管线全部偏置都由 4:2:0 引起。

## 未闭合与下一步取数

需要在最新 main、相同源码素材和相同帧上分别保存：解码后输入 RGB/YUV、GPU 混合前后中间 buffer、编码器接收前的 RGB/YUV buffer、编码后解码结果；记录格式、range、matrix、primaries、TRC、采样位置、编码参数及哈希。逐级对比同一组平坦块与全帧后，才能区分采样、矩阵/范围量化、WGSL 计算和输出 gamma/rounding 的贡献。当前不建议据此改混合公式或宣称根因已确认。
