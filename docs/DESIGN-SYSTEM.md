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

## 5. 聊天与工具卡（2026-12-25，0.3.14）

- `ui/primitives/tool-card.slint`：`ActivityIcon`（活动类型 → 图标，唯一一份）与 `ToolCard`（工具调用卡片）。
  - 属性：`icon` / `title` / `status`(0 运行 1 完成 2 失败 3 停止) / `status-label`（默认按 `codexChat.process*` 文案表）/ `stamp` / `detail` / `expandable` / `expanded` / `force-open` / `lines`（折叠时行数，默认 3）/ `muted-title`；回调 `toggled()` / `activated()`；`@children` 放卡片自己的动作行。
  - 外观：`Theme.field` 底、`Theme.r-sm` 圆角、1px `Theme.line` 边、`Theme.space-sm` 内边距；标题 `Theme.fs` + `weight-title`，状态 `Theme.fs-sm`，时间 `Theme.fs-xs`，详情 `Theme.fs-sm`。
- 使用方：`openfilm/codex-chat.slint` 的 `ProcessCard`（对话流里的步骤）与 `JournalCard`（活动日志/改动清单行）都继承 `ToolCard`，只加各自的附加行（失败原因、原声片段、定位/撤销按钮）。
- `ChatChip`（同文件）：引用与附件共用的 32px 芯片，避免两份重复标记。
- 规矩：新增工具/活动展示一律用 `ToolCard`，不要再在调用点自己画行。

## 6. 窗口断点（2026-12-25，0.3.15）

断点表在 `ui/theme/theme.slint` 的 `Theme.bp-*`，窗口级布局只读这一张表，不再写裸数字：

| token | 值 | 含义 |
|---|---|---|
| `bp-compact` | 600px | 低于它按手机式排布：弹层铺满窗口、设置页竖排 |
| `bp-narrow` | 680px | 低于它启动页卡片转窄版 |
| `bp-launch` | 860px | 低于它启动页链接两列（否则三列） |
| `bp-title` | 880px | 低于它标题栏按钮去文字只留图标 |
| `bp-standard` | 900px | 四席位编辑器可停靠的最小窗宽 |
| `bp-standard-work` | 870px | 停靠侧栏后标准布局需要的工作区宽 |
| `bp-share` | 1100px | 分析栏与编辑器并排所需工作区宽 |
| `bp-side` | 1290px | 分析作为侧栏（而非抽屉）所需工作区宽 |
| `bp-short` | 480px | 聊天面板低于此高度时行压缩 |

规矩：

- 窗口级判断写 `root.width < Theme.bp-compact` 这类形式；不要再出现 `root.width >= 900px`、`root.height < 480px` 裸值。
- 组件按**自身**宽度的响应（卡片列数、控件堆叠、占位文字缩短、`community-panel` 的列数阶梯、`export` 对话框列数）不是窗口断点，阈值留在组件里。
- 新增档位先加进 `bp-*` 表并在本节登记，再替换调用点。

## 7. 字幕专业表格（2026-12-26，0.3.16）

字幕工作台 (`ui/dialogs/captions.slint`, `CaptionWorkbenchForm`) 的字幕行从「按钮行」升级为表格：

- 列：勾选框（选择待剪句）｜ `#` 序号（右对齐 22px）｜ 入点（时间码，96px）｜ 字幕文本（自适应）｜ 时长（右对齐 46px）。
- 表头 `Theme.raised` 底，列宽与行一致（`CaptionTableRow` 与表头共用同一组宽度：26 / 22 / 96 / stretch / 46px，行内边距 `space-sm`，列间距 `gap`）。
- 行高 30px；选中行 `bg-selected` 底 + 左侧 2px accent 条；悬停 `field-hover`；行间 1px `line`。
- 表头勾选框 = 全选/全不选（`CaptionWorkbench.select-all-changed(on)` → `CaptionsMsg::WorkbenchSelectAll`，Rust 端 `check_all_cuts` 一次勾选当前轨所有未锁定字幕）；`all-checked` 由 Rust 发布。
- 行交互：单击选中，双击或 Enter 进入编辑区，Tab 聚焦时 `reveal-focus` 滚动可见。
- 数据：`CaptionWorkbenchRow` 增加 `ordinal`（1 起序号）与 `duration`（`{:.2}s`，由 `clip.duration / frame_rate` 得出）。
- 文案：`captions.tableTime` / `tableText` / `tableDuration` / `tableSelectAll`，25 个语言包同步补齐。

## 8. 素材库拖拽排序（2026-12-26，0.3.17）

素材网格 (`ui/workspace/media-pane.slint` `MediaGrid`) 支持卡内拖拽重排，落轨顺序跟网格显示一致：

- 拖起卡片跨过网格：`DropArea` 接管同一份 `media:<row>` 负载，在指针下算出落点槽位（卡中心前半 → 之前，后半 → 之后，夹在 `0..=items.length`），返回 `DragAction.copy`；松手发 `reordered(from, to-slot)` 给 `Editor.media-reordered` → `MediaMsg::Reorder`。
- 插入指示条：2px `Theme.accent` 竖条，贴在槽位所在卡左缘（末槽贴在最后一张右缘），`landing.has-drag` 变假即消失。
- 只管文档自己的顺序（`sort == 0`、无搜索词、非 Recent/项目架）；按名称/类型排序、搜索、Recent、项目架一律 `can-drop` 拒绝，拖拽继续原路。
- 文档命令 `Command::MoveMedia { media_id, index }`（index 为抽出该卡后的落位，越界夹到末尾，原位/未知 id 为空操作，可撤销）；`MediaBin::reorder_command` 把槽位换算成它。
- 落轨顺序：`MediaBin::laydown_order` 按**当前网格显示顺序**取选中卡（被视图隐藏的选中项按文档顺序补后），`placing.rs` 多选拖出与「添加到时间线」都用它；`AddSelectedAtPlayhead` 同步。
- 拒绝的拖拽不写新文案 key。
