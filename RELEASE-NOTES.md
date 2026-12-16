# BobbyCat v0.3.0

Local AI editing, complete: offline narration, beat-aware ducking, caption polish and ACP chat editing all land in one release.

## Added

- **ACP chat editing**: say one line and the AI edits your timeline, captions, narration and export — over local ACP, media never leaves the disk, each action pops an approval card you must accept, auto-reconnect on dropped links
- **Local narration**: Windows TTS, one independently editable clip per line, with voice cloning
- **Beat detection**: real onsets from decoded audio, automatic voice ducking, not a synthetic grid
- **Caption polish**: reworked caption lane and layout, styles land on the timeline
- **Chinese media catalog and 26 interface locales** synced; OpenFilm community panel, title bar and workspace panes reworked
- **B audio stage**: mix-bus measurement, per-clip QA, generate narration line-by-line onto the track

## Fixed

- Approval card no longer blocks the chat (no more "Command not approved.")
- Rough cuts keep track roles and read the visible caption lane first
- Muted clips are skipped by auto-placement

## Verified

- Two development lines merged (B audio + Kimi daily 61 items): **1292 passed / 6 skipped / 0 failed**
- MCP 50 tool definitions unchanged; clean build exit 0, version string and tool digests double-checked

## Before you install

Windows bundles are self-signed: click More info › Run anyway on the first SmartScreen prompt.
Trust once: `certutil -addstore -user Root bobbycat-cert.cer`

## Download

Windows x86_64: `BobbyCat-0.3.0-windows-x86_64-setup.exe` (installer) or `BobbyCat-0.3.0-Windows-x64.zip` (portable). See `SHA256SUMS.txt` and `manifest.json`.

## Known limitations (stated honestly)

- Auto-framing of a real person: walking shots pass, turning shots may still lose tracking
- 8 features are partially verified (raw audio analysis, model comparison, external services, machine migration); 93 human listening reviews not yet done
- Manual undo has an order constraint; hand-edits on pre-0.3 projects need re-adjustment

诛冬API交流群 QQ群：534440158
