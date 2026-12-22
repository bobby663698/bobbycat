# WB-01 不漂移基线文件哈希

记录时间：2026-12-16 18:22 GMT+8
工作树：`E:/bc-0301-workbuddy-20261216` @ `3bc1088`

| 文件 | SHA-256 |
|---|---|
| `src/crates/concat-mcp/src/tools.rs` | `9da7a2bf77d4b924302b5996a3100dc889120e0e83b272aedad3bb9b4b64cd0d` |
| `docs/MCP.md` | `213c4179c7ecec81b1f46b8a1fd7f99d086b77d9a276004edd33a1dced43637f` |
| `THIRD_PARTY_NOTICES.md` | `f799d2a24211921703bf980515075b73956bde5762a77066d88ea6eedc2bbe77` |

用途：0.3.1 期间 Codex 与我方均不得改这三处；最终交接时重新计算，若哈希变化必须有明确授权和真实冲突裁决。

schema 目标：`50 tools = ce124dbb5bcbabf169517143af9cc138358bdb5c2a07538b4842690cf8cc2022`，去掉 `autoedit_plan`、`autoedit_apply`、`autoedit_preview`、`voiceover_translate` 后 `46 tools = 5ceec4fdb1805d89be1156f137a7c84ac4f699e0aecb8cdb2a696d50e710f5c1`。

实际 tools/list 复核（18:23）：`concat-mcp.exe` 构建成功，headless 返回 50 个唯一工具；50 schema 与 46 schema 哈希均与基线一致，`new4_present` 为四个预期工具。结果文件：`WB-01-mcp-schema-hash.json`，原始响应：`mcp-tools-response.jsonl`。状态 PASS。
