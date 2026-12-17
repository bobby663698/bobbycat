# BobbyCat v0.3.1

A hard-fix pass on playback, tracking and the ACP link: zero dropped frames on replay, no more jumps when the subject turns away or is occluded, Codex discovery fixed; missing sounds and licence material completed in the package.

## Fixed and improved

- **ACP cannot find Codex**: the CLI probe now also checks `~/.codex/.sandbox-bin` and `~/.codex/bin` under the user profile, so an installed Codex outside PATH is found
- **Replay stutter**: replay warm-up, cadence guard and auto-degrade restore; a local 4K source peaking at 6.24 GB (over budget, exited) now finishes at 3.5–3.8 GB VRAM
- **Landscape and portrait replay**: 5 replays each, 28800 frames, zero dropped, duplicated or reordered frames; median first-frame request wait 67.3 ms → 2.3 ms
- **Tracking no longer drops the subject halfway**: every follow (mask, correction, privacy, reframe) that comes back incomplete automatically runs one denser retry, keeping it only when it reaches the end; walk10 sparse 22/30 lost → dense 89/89, kept 0.6363; walk9 sparse 6 points lost → dense 89/89, kept 0.7435; centre occlusion rejection blocks 64/64; boundary and stop guards hold
- **Chat audio**: new local read-only audio analysis module
- **UI**: sound tab, VU meter and Codex chat panel refinements
- **Package**:
  - all 216 community sound effects included (v0.3.0 shipped only 100, out of step with the manifest)
  - licence supplement merged (8 files): DeepFilterNet 3 MIT and Apache-2.0 texts, 20-poster source table, three audio indexes, Kenney Interface notice, supplement README
  - third-party notices now list Kenney RPG 50, IndieDevs 10, poster sources and in-package paths
  - bundled `Export-ChineseNarration.ps1` updated to the working-tree version (voice check and preview switch)

## Verified

- Regression core01: **752 passed / 7 skipped / 0 failed**; merged prod01: **1537 passed / 11 skipped / 0 failed**
- MCP 50 tool digests unchanged (`ce124dbb…`); clean build exit 0, version string 0.3.1 and tool digests double-checked
- Backward scrub, tracking and first-two-frame interval were independently re-run locally against the candidate test binary; figures match the fixing line's record

## Known issues (stated honestly)

- **Exact backward scrub still stutters**: 6.5 fps (median 112 ms, worst 624 ms); forward exact 57.5 fps is fine
- **First two replay frames**: after warm-up the first request takes 2.3 ms and the second 43.4 ms (66.2 / 5.4 ms unwarmed). In absolute terms both finish earlier: first frame 27.3 vs 78.3 ms, second 81.9 vs 96.4 ms; the "slower second frame" is the first arriving sooner, backend fetch is still 0.09 ms
- **Replay in reverse, last group**: portrait stalls from the 3rd pass; interpolated group captured only 24527 / 28800 frames
- **Full quality, no-proxy and timeline reverse drag** still stutter; slow turn loses 8 of 30
- **Old-project desktop GUI export keep-alive** not re-verified on the desktop path this round (MCP background export of two projects exited 0 with frame-identical output)
- 93 human listening reviews, a second machine, clean Windows install and upgrade, independent model quota — external conditions missing, not filled in

## Before you install

Windows bundles are self-signed: click More info › Run anyway on the first SmartScreen prompt.
Trust once: `certutil -addstore -user Root bobbycat-cert.cer`

## Download

Windows x86_64: `BobbyCat-0.3.1-windows-x86_64-setup.exe` (installer) or `BobbyCat-0.3.1-Windows-x64.zip` (portable). See `SHA256SUMS.txt` and `manifest.json`.

诛冬API交流群 QQ群：534440158
