# 待提交 issue 草稿：调查混合卡预览与导出的像素偏差

建议标签：`bug`、`mixed-card`。只读查询显示 `bug` 已存在，`mixed-card` 尚不存在；若需同时使用两者，应先创建后者。

## 范围与现状

这是混合卡预览/导出像素差异的独立问题，与现有 issue [#3](https://github.com/bobby663698/bobbycat/issues/3) 的导出备注本地化不同。#3 在线状态仍为 open；历史验收回执记载本地化已在 `f54b924ad53dbbfa005d644c7540342b65410315` 实现并通过实窗验收。

下述数据来自 2026-11-25、`dade5dee92d5aa3ac8b4715c7b5d2db1e85dffe3` 的历史验收，**尚未证明最新 main 仍可复现**。请在最新 main 重新取数并记录构建、命令和日志后，再归因或确定修复。

## 输入素材

- 合成双轨素材：`TEST-lower-colours.mp4`（2,696 B）和 `TEST-upper-colours.mp4`（3,693 B）。
- 测试包：`blend-photocopy-install.zip`；内置 Normal 与 Lighten 分别作为对照。
- 夹具：`E:/MCPP/backup/BobbyCat-外部混合卡-20261124/evidence-20261125/frozen-primary/fixtures/project-photocopy/`。

## 复现步骤

1. 安装 Photocopy 混合卡，打开上述合成双轨工程，并确认图层顺序正确。
2. 在 `t=0.5 s` 获取 `320×180` 的原生预览帧；导出 H.264，并在同一时间点解码成同尺寸 RGB 帧。
3. 对预览与导出逐通道相减，记录像素的最大绝对差和全通道平均绝对差；分别使用 Normal、内置 Lighten 重复对照。
4. 使用 ProRes 4444 重导，并分别记录默认解码与显式 BT.709 limited→full 解码的结果。保留各项实际命令、解码元数据、软件版本和日志。

历史证据使用原生 MCP 预览、同尺寸 RGB 比较，未涉及屏幕缩放。源素材的颜色元数据未声明，历史记录中的源 RGB 样本来自 PyAV 默认解码，不能直接当作着色器的场景线性输入。

## 实际结果（历史）

- 平坦区 102 块的 RGB 平均偏差约为 `[-0.941176, -1.705882, -0.823529]`；Normal 对照也有负偏置。既有两种 range 重解码没有改变 H.264 解码像素。
- Photocopy H.264：最大差 `24`，MAE `1.3370833333333334`；Lighten H.264：最大差 `40`，MAE `1.3922974537037036`。
- 两组 **最大值的差** 为 `16`，MAE 差为 `0.0552141203703702`；`16` 不是已定位的单个像素误差。
- Photocopy ProRes 4444 在显式 BT.709 limited→full 解码下：最大差 `2`，MAE `0.0012905092592592593`。原 MOV 的矩阵等元数据仍未声明，因此不能据此声称默认播放器行为已正确。

## 期望结果

在最新 main 上取得可复现的预览/导出对照，厘清解码、色彩范围、矩阵、采样和舍入各自的贡献；定位最大差发生的位置及其来源。修复若涉及混合公式，先提供同一素材和帧的 A/B 数据。未定位前保持现有公式，不把共性偏差直接归咎于外部卡。

## 影响范围

预览和导出之间的色彩与像素一致性可能受影响。历史数据只覆盖合成素材与记录的条件，不代表所有素材或最新构建均受影响。

## 证据

- 汇总：`E:/MCPP/backup/BobbyCat-外部混合卡-20261124/evidence-20261125/frozen-supplement/supplement-acceptance-results-20261125.json`
- 各组最大差坐标、预览/导出 RGB 和源样本：`E:/MCPP/backup/BobbyCat-外部混合卡-20261124/evidence-20261125/frozen-supplement/evidence/max-point-details-20261125.json`
- Photocopy 原始对照：`E:/MCPP/backup/BobbyCat-外部混合卡-20261124/evidence-20261125/frozen-primary/evidence/valid-layered/comparison/pixel-difference.json`
- #3 历史验收：`E:/MCPP/backup/BobbyCat-issue-3-verification-20261125/验收回执.md`
