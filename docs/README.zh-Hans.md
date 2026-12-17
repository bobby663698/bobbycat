<div align="center">

<img src="assets/icons/bobbycat_logo_512.png" alt="BobbyCat" width="112" />

# BobbyCat

### 免费 · 开源 · 100% 本地的视频编辑器

### 用 ACP 智能对话剪片：说一句话，AI 直接动手剪

[![Version](https://img.shields.io/github/v/release/bobby663698/bobbycat?style=flat&labelColor=212123&color=0568FD&label=Version)](https://github.com/bobby663698/bobbycat/releases)
[![Downloads](https://img.shields.io/github/downloads/bobby663698/bobbycat/total?style=flat&labelColor=212123&color=0568FD&label=Downloads)](https://github.com/bobby663698/bobbycat/releases)
[![License](https://img.shields.io/badge/License-AGPL%20v3-0568FD?style=flat&labelColor=212123)](LICENSE)
[![Languages](https://img.shields.io/badge/Languages-26-0568FD?style=flat&labelColor=212123)](docs/)

</div>

## 这是什么

BobbyCat 是一款完全在本机运行的视频编辑器。自动字幕、文字转语音与音色克隆、抠像换背景、关键帧动效、特效标题、多轨道剪辑、4K 导出，装好就能剪。

没有水印、没有账号、没有订阅、没有上传。素材一步都不离开硬盘，模型在设置里下载一次，之后离线可用。适合抖音、Reels、Shorts 竖屏短片，YouTube 长视频，教程录屏与播客片段。

从 0.3 起，本地配音、音乐踩点与 **ACP 智能对话剪片**一并补齐，AI 能力全部跑在本机。

## 核心：ACP 智能对话剪片

BobbyCat 内置 ACP（Agent Client Protocol）智能体对话，**用大白话下指令，AI 直接在你自己的项目里动手剪**——不是生成一段文字建议，是真的改时间线、加字幕、配音、导出。

- **对话即剪辑**：「把这段口播的字幕加上」「慢速 0.8 倍并配乐」「按节拍卡点」——一句话说清需求，AI 边想边做，实时流式反馈
- **全程在你机器上**：对话走本地 ACP 协议，素材和指令不出硬盘，断网照用
- **每步可见可控**：AI 要执行操作会弹审批卡，你点头才动手；连接断开自动重连，状态实时可见
- **按项目上下文干活**：AI 读得到当前时间线、轨道、字幕轨，接着你手上的活往下剪

> 面向开发者：对话层走 ACP 标准协议（`thread/start`、`turn/start`、流式 delta），另有内置 MCP 服务 50 工具与 JSON-RPC 接口，脚本和代理可直接驱动。

## 四项能力

<table>
  <tr>
    <td valign="top" width="50%">

**AI 创作**

- **本地配音** — 一行文案一个片段，单独改单独配，带音色克隆
- **自动字幕** — 本机识别生成，选模型大小，样式直接落时间线
- **ACP 智能对话剪片** — 一句话下指令，AI 直接改时间线（见上）

    </td>
    <td valign="top" width="50%">

**剪辑核心**

- **多轨道时间线** — 视频、图片、文字随便叠，磁吸对齐不手抖
- **关键帧曲线** — 位置缩放旋转透明度，都能打关键帧调曲线
- **特效转场** — 100 款滤镜特效，预览里实时看效果

    </td>
  </tr>
  <tr>
    <td valign="top" width="50%">

**音频**

- **音乐踩点** — 识别真实节拍，人声自动闪避
- **一键修音** — 降噪、人声增强、响度对齐
- **变声效果** — 花栗鼠、机器人、电话音

    </td>
    <td valign="top" width="50%">

**导出与自动化**

- **多格式导出** — H.264 / HEVC / AV1，最高 4K 60、10-bit
- 面向开发者：MCP 服务 50 工具 · JSON-RPC 接口

    </td>
  </tr>
</table>

## 下载

到 [Releases](https://github.com/bobby663698/bobbycat/releases) 取 Windows 安装包：`BobbyCat-0.3.1-windows-x86_64-setup.exe` 或 `.msi`。

Windows 安装包由 CI 签名（当前是自签证书，发布页附带 `bobbycat-cert.cer`）。信任证书后不再提示「未知发布者」：

```
certutil -addstore -user Root bobbycat-cert.cer
```

不装也能用：点 **更多信息** › **仍要运行**。每个文件的 SHA-256 在发布页 `SHA256SUMS.txt` 里，模型来源见 `manifest.json`。macOS、Linux、Android 构建仍在仓库里，需要时打开即用。

## 从源码构建

需要 Rust 1.93 或更新（见 `src/Cargo.toml` 的 `rust-version`）、FFmpeg 7+ 开发库、cmake 和一个 C++ 编译器。

- **Windows：** 从 [FFmpeg 官方下载页](https://ffmpeg.org/download.html#build-windows) 取 BtbN 的 `win64-gpl-shared` 构建，解压后把 `FFMPEG_DIR` 指向它
- **macOS：** `brew install ffmpeg`
- **Linux：** 用发行版自带的 FFmpeg（7 以上），否则同 Windows 用 BtbN `shared` 构建并设 `FFMPEG_DIR`

```sh
cd src
cargo run -p concat                    # 打开编辑器
cargo build --profile app -p concat    # 发布版二进制（fat LTO，已 strip）
cargo test                             # 测试
cargo fmt --check && cargo clippy --all-targets -- -D warnings
```

改了界面文案，跑一次 `python3 scripts/locales.py` 让字符串清单保持同步。

原创音效由 `python3 tools/make_audio.py` 生成。离线音效库还包含 Kenney 的 CC0 音效。来源和许可见 [音效库说明](docs/AUDIO_LIBRARY.md)。

## 反馈与讨论

- 提 Bug、要功能：[Issues](https://github.com/bobby663698/bobbycat/issues/new)
- 用法、作品、想法：[Discussions](https://github.com/bobby663698/bobbycat/discussions)
- 接口文档：`docs/` 目录，MCP 见 [docs/MCP.md](docs/MCP.md)

## 许可

- 本体以 [AGPL-3.0-or-later](LICENSE) 发布。
- 闭源商用需要商业授权，见 [LICENSING.md](LICENSING.md)。
- 内置音效库采用 CC0-1.0。第三方素材归属见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
