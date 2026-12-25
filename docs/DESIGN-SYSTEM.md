# BobbyCat 设计系统与组件库规矩

来源：2026-12-25 定稿（Fluent 2 为主、Apple HIG 与 Carbon 为辅、Material 3 管自适应）。
唯一真相源：`src/crates/concat/ui/theme/theme.slint` 的 `Theme` 全局。

## 1. 只用 Theme，不写裸值

| 类别 | token | 值 |
|---|---|---|
| 间距 | `Theme.space-xs` / `gap` / `space-sm` / `space` / `pad` / `space-lg` | 4 / 6 / 8 / 12 / 16 / 24 px |
| 圆角 | `Theme.r-xs` / `r-sm` / `r` | 4 / 6 / 8 px |
| 字号 | `Theme.fs-xs` / `fs-sm` / `fs` / `fs-lg` / `fs-xl` / `fs-display` | 10 / 11 / 12 / 14 / 15 / 34 px |
| 字重 | `Theme.weight-body` / `weight-title` / `weight-display` | 400 / 600 / 700 |
| 阴影 | `Theme.shadow` / `Theme.shadow-soft` | 随主题 |
| 颜色 | 见 `theme.slint`；语义色（`fg`/`panel`/`accent`/`danger`…）都从 `Theme` 读 | — |

写法：`padding: Theme.space;`、`spacing: Theme.gap;`、`border-radius: Theme.r-sm;`。
1px 细线与 0px 不换 token，2/3/5/10/14/18 等不在尺度上的旧值暂保持，新代码不得再新增。

## 2. 新界面开发顺序（Kimi 6 条，落文）

1. 先复用 `ui/primitives/` 已有组件（`SearchField`、`Modal`、`ContextMenu`、`SegmentedControl`、`NumberField`、`ToastLayer`、`TooltipLayer`、`FocusRing` 等）。
2. 再看 Slint 标准组件与成熟开源交互（cmdk、Sonner、Dropzone、Floating UI、dnd-kit、TanStack Table、Embla、Number Flow）。
3. 参考经过验证的开源交互设计，不凭空造。
4. 确实没有合适组件才自行开发。
5. 新组件统一进 `ui/primitives/` 并在 `primitives.slint` 导出，供全项目复用。
6. 交付前检查：窄窗口、最大化、125% / 150% 缩放、鼠标点击与键盘操作。

## 3. 现状（2026-12-25）

- 间距/圆角/字号：77 个文件、575 处已换 token（`d48b635`）。
- 非 theme 目录 hex 剩余 101 处，均为内容色：色板/色轮/棋盘格/ avatar 底色/通道 RGB/缩略图角标（`#000000a0`、`#111111cc` 等），不随主题切换，暂留。
- px 剩余集中在组件尺寸（`height`/`width`/`size`/`icon-size`）与不在尺度上的旧间距值。

## 4. 检查

```bash
cd src/crates/concat/ui
# 新增的裸间距/圆角/字号（应无输出）
grep -rnE '\b(padding(-(left|right|top|bottom))?|spacing|gap|border-radius|font-size): *(4|6|8|12|16|24|10|11|14|15)px\b' --include=*.slint . | grep -v '^./theme/'
```
