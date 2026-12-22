# WB-03 / WB-04 源码版本与 ACP 主位复核

时间：2026-12-16 18:12 GMT+8
工作树：`E:/bc-0301-workbuddy-20261216`（`wb/0.3.1-review`，起点 `3bc1088`）

## WB-03 版本串

- `src/Cargo.toml`：`version = "0.3.0"`。
- `RELEASE-NOTES.md`：标题 `# BobbyCat v0.3.0`，资产名 `BobbyCat-0.3.0-windows-x86_64-setup.exe`、`BobbyCat-0.3.0-Windows-x64.zip`。
- `RELEASE-NOTES.zh-CN.md`：标题 `# BobbyCat v0.3.0`，资产名同上。
- 结论：源码与发布说明版本一致，未见 0.2.x 残留版本号误写。

## WB-04 ACP 主位表述

- `README.md`：`## Core: ACP chat editing` 位于 Hero 之后的功能主线；开发者/协议细节以引用块放在 ACP 段内，未抢主位。
- `docs/README.zh-Hans.md`：`## 核心：ACP 智能对话剪片` 位于对应主线；开发者细节同样降为引用块。
- 两版均包含一句话功能说明：英文 `Core: ACP chat editing`、中文 `核心：ACP 智能对话剪片`，且功能列表单列 ACP 条目。
- 结论：主页主次符合要求，ACP 是核心，MCP/开发者能力为脚注级说明。

状态：PASS。
