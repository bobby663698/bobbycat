# WB-05 / WB-06 对话过程与计时复核

时间：2026-12-16 18:18 GMT+8
基线：`E:/bc-0301-workbuddy-20261216` @ `3bc1088`

## WB-05 工具卡与“读文件头 ≠ 看画面/听声音”

源码证据 `src/crates/concat/src/codex_chat.rs`：
- `tool_step()`：`media_probe => "读取文件头"`；`preview_frame | autoedit_preview => "请求取帧"`；`project_get | timeline_read => "检查时间线"`；编辑类工具另有“裁剪片段/放置片段/调整构图”等标签。
- `process_row()`：`mcpToolCall`/`dynamicToolCall`/`commandExecution` 归为 `act`，外部工具或非 bobbycat 服务归 `notice`；`media_probe` 在 `ui_tick_samples` 与工具标签中都单列，不会被写成“看过视频”。
- 失败状态由 `item_status()` 落到卡片，flow04 的 `timeline_read` 为 failed，仍在同一轮显示。

证据文件：
- `E:/bobbycat/Codex工作区/BobbyCat-Kimi剩余-20261216/验收证据/kimi-bin16/timing04.json`：flow04 的 `ui_tick_samples` 依次出现“读取文件头、请求取帧、检查时间线、裁剪片段、挑选候选片段”，两轮均可定位。
- `E:/bobbycat/Codex工作区/BobbyCat-Kimi剩余-20261216/复验准备/流程核实/kimi-bin17/run01/media-report.json`：`tools: 50`、`schema: ce124dbb…`、`mediaHeader: "AAC metadata only"`、`model: false`、`heardAudio: false`、`window: false`、`cardVisibilityChecked: false`。即真实媒体探测只读文件头，未做画面/声音分析。

结论：源码与证据支持“同一轮区分读文件头、取帧、分析、编辑、失败”；但真实模型/真人听辨仍不算已验，维持“部分验证”。

## WB-06 计时口径

源码证据 `src/crates/concat/src/codex_chat.rs`：
- `first_ui_text_ms` 在首条 assistant 文本可见时记录；
- `first_delta_ms`、`first_tool_ms`、`total_ms`、`delta_count`、`outcome` 在 turn 结束时统一输出；
- 日志字段分开，不和提示动画混为一谈。

证据文件：
- `timing04.json` chatflow：feedback 214/194 微秒；首工具 856/868 毫秒；首字上屏 6670/6679 毫秒；总计 6975/6986 毫秒；`candidate_ready_ms: null`。说明该场景没有“首个可用候选”的计时，不能拿别的场景补。
- `pair5.json`：有 `manualReviewRequired: true`、`candidate-clock.json` 哈希与多帧采样，属于双方案对照场景；交接文档里的候选区间来自该场景，不等同于 timing04 同一轮。
- `复验准备/取帧计时/kimi-bin17/run01/receipt.json`：四帧一组逐次请求与一次排队的中位耗时 22.99 / 20.57 毫秒，仅说明取帧策略对照。

结论：现有证据支持分项计时与“不同场景不可拼接”的谨慎口径；Kimi3-02 仍应保留“部分验证”，0.3.1 若要做，必须补同一脚本、同一素材、同一轮的首候选计时。
