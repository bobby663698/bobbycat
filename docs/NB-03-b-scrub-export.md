# NB-03-b 精确倒拖与桌面导出保活

- 夜班源代码相同的 concat-media 真实40秒H.264成片探针 exit 0；精确倒拖 7.0fps，P90 409ms，最慢565ms，近帧倒拖37.5fps但最坏偏差125帧。性能目标未通过。证据 build/scrubnight/cargo.log、result.json、source.patch。
- 新增 GUI 受测入口及隔离源工程拷贝/导出/解码/窗口存活脚本保存在 track/export_window.py 和 build/steps.rs，未进入产品。
- 02:04 导出观测版编译前检测物理可用6864MiB，低于7168MiB门槛，直接退出，未运行导出。随后物理可用7240MiB，仍低于 GUI 安全起点8000MiB，其他 BobbyCat 正在运行。不关闭用户或WB进程。按阻塞跳过规则移交待复验。
- 下一项 NB-04-a 左导航收窄。此前后台 MCP 导出成功不能替代本轮 GUI 保活。
