# Third-party notices

## FFmpeg (Windows x64, ABI 62)

This build dynamically links against BtbN's FFmpeg win64 LGPL shared 8.1 build, version n8.1.3-9-g29e619e767-20260930. The package ships avcodec-62, avdevice-62, avfilter-11, avformat-62, avutil-60, swresample-6 and swscale-9 as separate DLLs. This FFmpeg build is licensed under LGPL-3.0-or-later. See the accompanying LGPL v3 and referenced GPL v3 texts, build configuration and DLL SHA-256 list.

Binary release: https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/autobuild-2026-09-30-13-08
Release asset: ffmpeg-n8.1.3-9-g29e619e767-win64-lgpl-shared-8.1.zip
Upstream archive SHA-256: 3e47bda1607740550141e37c0e49d1e5182b34699f15adfd137ee266d346811a
FFmpeg source revision: https://github.com/FFmpeg/FFmpeg/commit/29e619e767

### FFmpeg on other platforms

- macOS: FFmpeg 8.1 compiled from source by `src/scripts/ffmpeg-macos.sh`,
  LGPL-2.1-or-later, linking libvpx (BSD-3-Clause,
  https://chromium.googlesource.com/webm/libvpx), SVT-AV1 (BSD-3-Clause-Clear
  with the Alliance for Open Media patent licence,
  https://gitlab.com/AOMediaCodec/SVT-AV1), Opus (BSD-3-Clause,
  https://opus-codec.org) and dav1d (BSD-2-Clause,
  https://code.videolan.org/videolan/dav1d), as Homebrew builds them.

- Linux: BtbN's `lgpl-shared` build
  (https://github.com/BtbN/FFmpeg-Builds), LGPL-3.0-or-later, which links
  the same libraries and libaom (BSD-2-Clause), the GPUs' encoder headers,
  OpenH264 (BSD-2-Clause, https://github.com/cisco/openh264) and Kvazaar
  (BSD-3-Clause, https://github.com/ultravideo/kvazaar). BobbyCat encodes
  H.264 with OpenH264 only where nothing of the platform's does - Linux
  without a GPU encoder - and HEVC with
  Kvazaar only where no GPU encoder or Media Foundation's takes it.
  OpenH264 compiled from source, as BtbN's is, does not carry Cisco's
  patent licence, which covers Cisco's own binary only; neither carries
  any HEVC patent licence.

- Android and iOS: an LGPL-2.1-or-later build compiled from FFmpeg's source
  by `src/scripts/ffmpeg-mobile.sh`, with the platform's codecs and nothing
  else, linked statically.

## Frei0r v2.4.1

Brightness, Contrast0r and Invert0r are bundled as dynamically loaded GPL
plugins, in the `frei0r` folder beside the program.
Upstream revision: 772d2e5edb96cd7368ed99fe9d510e781be7adf6.
License, corresponding source and the Windows CMake build recipe are in
`licenses/Frei0r`.

## whisper.cpp

Transcription compiles whisper.cpp (https://github.com/ggml-org/whisper.cpp,
MIT) and ggml into the app through the `whisper-rs` crate. Whisper models
originate at https://huggingface.co/ggerganov/whisper.cpp (MIT); BobbyCat
mirrors them and downloads them on demand from that mirror, and never
bundles them. See "The model mirror" below.

BobbyCat bundles two models:

- Silero VAD v6.2.0 in whisper.cpp's format (`ggml-silero-v6.2.0.bin`, from
  https://huggingface.co/ggml-org/whisper-vad, MIT; Silero VAD itself is MIT,
  https://github.com/snakers4/silero-vad, Copyright (c) 2020-present Silero
  Team). It finds where the speech is, so captions are timed from it.
- DeepFilterNet 3's ONNX export (`enc.onnx`, `erb_dec.onnx`, `df_dec.onnx`
  from `models/DeepFilterNet3_onnx.tar.gz` at
  https://github.com/Rikorose/DeepFilterNet, Copyright (c) 2021 Hendrik
  Schröter, code and weights dual-licensed MIT or Apache-2.0; BobbyCat takes
  it under MIT). It is voice isolation's model. The licence texts are in
  `src/crates/concat-speech/assets/deepfilternet3/`.

## Slint (GPL-3.0-only, or Royalty-free for commercial builds)

The `concat` crate (`src/crates/concat`) builds against
[Slint](https://github.com/slint-ui/slint), which its authors offer under
**any one** of three licences, at the user's choice: a Royalty-free licence, a
paid commercial licence, or **GNU GPL-3.0-only**.

**BobbyCat as published here, under AGPL-3.0-or-later, uses Slint under the
GPL-3.0-only option.** Builds of BobbyCat distributed under a commercial licence
from its owner use Slint under the Slint Royalty-free Desktop, Mobile, and Web
Applications License 2.0, which the owner accepted on 3 November 2026, with
Slint's attribution badge on the page BobbyCat is downloaded from.

For the GPL-3.0-only option, section 13 of the GPL-3.0 exists for exactly this
combination:

> Notwithstanding any other provision of this License, you have permission to
> link or combine any covered work with a work licensed under version 3 of the
> GNU Affero General Public License into a single combined work, and to convey
> the resulting work.

So the combined binary is conveyable. Slint's portion remains GPL-3.0-only,
BobbyCat's portion remains AGPL-3.0-or-later, and the AGPL's section 13 network
requirement applies to the combination as a whole. Anyone forking BobbyCat takes
Slint under the GPL-3.0 with it; the Royalty-free licence is the owner's, and
does not pass to a fork.

Slint pulls in its Skia renderer (see `src/crates/concat/Cargo.toml`) along
with winit and their transitive crates, which are
predominantly MIT/Apache-2.0/BSD licensed. The Skia renderer crate,
`i-slint-renderer-skia`, is built from a patched copy in
`src/patches/i-slint-renderer-skia`; its changes are listed in
`src/patches/README.md` and marked `BobbyCat:` in the source.
`cargo tree -p concat` gives the resolved set of any given build.

## Fonts

The window and the title painter embed the interface's font into the binary
(`src/crates/concat/build.rs`, `EmbedResourcesKind::EmbedFiles`, and
`include_bytes!` in `concat-text`), so a distributed binary carries it and its
licence travels with it. The files and the full licence text are in
`src/crates/concat-text/fonts/`.

- **Hanken Grotesk**: Copyright 2021 The Hanken Grotesk Project Authors
  (https://github.com/marcologous/hanken-grotesk), SIL Open Font License
  1.1. The Regular, Medium, SemiBold, Bold and Italic static instances are
  embedded. See `fonts/LICENSE-HankenGrotesk.txt`.

These are the base fonts every title can use, embedded by `concat-text`
(`BASE_FONTS`) and registered with the window for the text presets. Each
file's licence is beside it in `src/crates/concat-text/fonts/`, as
`LICENSE-<Family>.txt`; OFL is the SIL Open Font License 1.1.

- **Inter**: Copyright 2016 The Inter Project Authors (https://github.com/rsms/inter). OFL. See `fonts/LICENSE-Inter.txt`.
- **Montserrat**: Copyright 2024 The Montserrat Project Authors (https://github.com/JulietaUla/Montserrat). OFL. See `fonts/LICENSE-Montserrat.txt`.
- **Space Grotesk**: Copyright Florian Karsten. OFL. See `fonts/LICENSE-SpaceGrotesk.txt`.
- **Archivo Black**: Copyright 2017 The Archivo Black Project Authors (https://github.com/Omnibus-Type/ArchivoBlack). OFL. See `fonts/LICENSE-ArchivoBlack.txt`.
- **Bebas Neue**: Copyright 2010 Dharma Type. OFL. See `fonts/LICENSE-BebasNeue.txt`.
- **Anton**: Copyright 2020 The Anton Project Authors (https://github.com/googlefonts/AntonFont). OFL. See `fonts/LICENSE-Anton.txt`.
- **DM Serif Display**: Copyright 2014-2018 Adobe, with Reserved Font Name 'Source'; Copyright 2019 Colophon Foundry. OFL. See `fonts/LICENSE-DMSerifDisplay.txt`.
- **Abril Fatface**: Copyright 2011 TypeTogether. OFL. See `fonts/LICENSE-AbrilFatface.txt`.
- **Bangers**: Copyright 2010 The Bangers Project Authors. OFL. See `fonts/LICENSE-Bangers.txt`.
- **Permanent Marker**: Copyright Font Diner. Apache License 2.0. See `fonts/LICENSE-PermanentMarker.txt`.
- **Pacifico**: Copyright 2018 The Pacifico Project Authors. OFL. See `fonts/LICENSE-Pacifico.txt`.
- **Lobster**: Copyright 2010 The Lobster Project Authors, with Reserved Font Name "Lobster". OFL. See `fonts/LICENSE-Lobster.txt`.
- **Caveat Brush**: Copyright 2015 Google Inc. OFL. See `fonts/LICENSE-CaveatBrush.txt`.
- **Staatliches**: The Staatliches Project Authors. OFL. See `fonts/LICENSE-Staatliches.txt`.
- **Black Ops One**: The Black Ops One Project Authors. OFL. See `fonts/LICENSE-BlackOpsOne.txt`.
- **Germania One**: The Germania One Project Authors. OFL. See `fonts/LICENSE-GermaniaOne.txt`.
- **Atomic Age**: The Atomic Age Project Authors. OFL. See `fonts/LICENSE-AtomicAge.txt`.
- **Hammersmith One**: The Hammersmith One Project Authors. OFL. See `fonts/LICENSE-HammersmithOne.txt`.
- **Secular One**: The Secular One Project Authors. OFL. See `fonts/LICENSE-SecularOne.txt`.
- **Londrina Solid**: The Londrina Solid Project Authors. OFL. See `fonts/LICENSE-LondrinaSolid.txt`.
- **Bungee Hairline**: The Bungee Project Authors. OFL. See `fonts/LICENSE-BungeeHairline.txt`.
- **Rubik Scribble**: The Rubik Scribble Project Authors. OFL. See `fonts/LICENSE-RubikScribble.txt`.
- **Shadows Into Light Two**: The Shadows Into Light Two Project Authors. OFL. See `fonts/LICENSE-ShadowsIntoLightTwo.txt`.
- **Pixelify Sans**: The Pixelify Sans Project Authors. OFL. See `fonts/LICENSE-PixelifySans.txt`.
- **Google Sans Code**: The Google Sans Code Project Authors. OFL. See `fonts/LICENSE-GoogleSansCode.txt`.
- **Kosugi Maru**: Copyright MOTOYA Co., Ltd. Apache License 2.0. See `fonts/LICENSE-KosugiMaru.txt`.
- **Frijole**: The Frijole Project Authors. OFL. See `fonts/LICENSE-Frijole.txt`.
- **Emilys Candy**: The Emilys Candy Project Authors. OFL. See `fonts/LICENSE-EmilysCandy.txt`.
- **Mystery Quest**: The Mystery Quest Project Authors. OFL. See `fonts/LICENSE-MysteryQuest.txt`.
- **Zen Tokyo Zoo**: The Zen Tokyo Zoo Project Authors. OFL. See `fonts/LICENSE-ZenTokyoZoo.txt`.

The Noto faces in `src/crates/concat-text/fonts/` are the fallback for the
scripts the other faces do not draw, in the interface and in titles and
captions alike, compiled into the binary once
(`src/crates/concat-text/src/lib.rs`, `SCRIPT_FALLBACKS`). Each is the
Regular face from the notofonts project's own release, cut down with
fonttools' `pyftsubset`; the release, the SHA-256 of the archive it came
in and the command that cut it are recorded beside each face there. A subset is a Modified
Version under the OFL, and keeps the family name the release gave it, as
the OFL allows for Noto, which reserves no font name.

- **Noto Sans CJK SC** (a subset: GB 2312, Big5 level 1, JIS X 0208, the Hangul of KS X 1001 and the kana): Copyright 2014-2021 Adobe (http://www.adobe.com/), with Reserved Font Name 'Source'. OFL. See `src/crates/concat-text/fonts/LICENSE-NotoSansCJK.txt`.
- **Noto Sans Arabic UI** 2.011 (a subset: the Arabic block and the characters the Arabic, Persian and Urdu interface uses): Copyright 2022 The Noto Project Authors (https://github.com/notofonts/arabic). OFL. See `src/crates/concat-text/fonts/LICENSE-NotoSansArabicUI.txt`.
- **Noto Sans Hebrew** 3.001 (a subset: the Hebrew block): Copyright 2022 The Noto Project Authors (https://github.com/notofonts/hebrew). OFL. See `src/crates/concat-text/fonts/LICENSE-NotoSansHebrew.txt`.
- **Noto Sans Devanagari** 2.007 (a subset: the Devanagari block): Copyright 2022 The Noto Project Authors (https://github.com/notofonts/devanagari). OFL. See `src/crates/concat-text/fonts/LICENSE-NotoSansDevanagari.txt`.
- **Noto Sans Bengali** 3.011 (a subset: the Bengali block): Copyright 2022 The Noto Project Authors (https://github.com/notofonts/bengali). OFL. See `src/crates/concat-text/fonts/LICENSE-NotoSansBengali.txt`.
- **Noto Sans Thai** 2.002 (a subset: the Thai block): Copyright 2022 The Noto Project Authors (https://github.com/notofonts/thai). OFL. See `src/crates/concat-text/fonts/LICENSE-NotoSansThai.txt`.

The licence does not permit selling the font on its own; shipping the
`fonts/` directory as it stands satisfies it.

## Text to speech

Text to speech on the desktop is Chatterbox Turbo (MIT,
https://huggingface.co/ResembleAI/chatterbox-turbo-ONNX, Resemble AI), driven
through ONNX Runtime directly, from Resemble's own ONNX export, downloaded on
demand from the model mirror. Its GPT-2 tokenizer is read by the tokenizers
crate (Apache-2.0). Resemble's Python package stamps a Perth watermark on what
it speaks; the ONNX pipeline carries no such step and BobbyCat adds none, which
MIT permits and which anyone passing the sound off as a person's should know
is not there. On a phone, text to speech is the phone's own system voice, which
BobbyCat neither ships nor downloads.

Chatterbox reads in the voice of a short recording. Its four stock voices
ship inside the app in `src/crates/concat-speech/voices/`: ten seconds each
from LibriVox readings by Elizabeth Klett, Mark F. Smith, Ruth Golding and
Bob Neufeld (https://librivox.org). LibriVox readers dedicate their
recordings to the public domain, and archive.org files each of these under
a public-domain licence; `voices/README.md` names each source file. BobbyCat
credits the readers though nothing requires it.
Reading in the voice of any other recording is a use the person doing it is
answerable for: BobbyCat offers it for the narrator's own voice, and no one's
voice should be cloned without their consent.

Releases up to 0.2.8 also used the sherpa-onnx runtime (Apache-2.0), which
carried espeak-ng (GPL-3.0-or-later), with the Kokoro (Apache-2.0) and Pocket
TTS (CC-BY-4.0) voices; those releases' own notices describe them. No current
build contains any of them.

## ONNX Runtime

The cutout models run on Microsoft's ONNX Runtime
(https://github.com/microsoft/onnxruntime, MIT), through the `ort` crate
(https://github.com/pykeio/ort, MIT OR Apache-2.0). On Apple silicon and
the phones it is linked into the app from pyke's builds of it; an Intel
Mac's bundle carries Microsoft's last shared build for that machine in
`Contents/Frameworks`. The Linux and Windows bundles ship Microsoft's own
shared build of ONNX Runtime 1.28.0 beside the binary - `lib/libonnxruntime.so.1.28.0` on Linux,
`onnxruntime.dll` beside `concat.exe` on Windows - unmodified, as Microsoft publishes it
at https://github.com/microsoft/onnxruntime/releases/tag/v1.28.0. Its
licence (MIT, Copyright (c) Microsoft Corporation) and third-party
notices are in that release's archive.

## Microsoft Visual C++ runtime (Windows)

The Windows bundles and installers carry the Microsoft Visual C++ runtime
DLLs the program and its DLLs import - `vcruntime140.dll`,
`vcruntime140_1.dll`, `msvcp140.dll` and their kin, whichever the build
finds imported - copied unmodified from the redistributable folder of the
Visual Studio that built the release (`VC\Redist\MSVC\<version>\<arch>\
Microsoft.VC14x.CRT`). They are Microsoft's, not BobbyCat's, and are not
covered by BobbyCat's licence: they are redistributed under the terms
Microsoft sets for them, the Microsoft Software License Terms for Visual
Studio and its list of distributable code (for Visual Studio 2022,
https://learn.microsoft.com/visualstudio/releases/2022/redistribution),
which permit shipping them alongside an application that uses them.

## The cutout models

Remove background runs four models, none of which ship inside the app
except the first:

- Google's MediaPipe Selfie Segmentation (Apache-2.0), in the ONNX
  conversion published by the ONNX Community
  (https://huggingface.co/onnx-community/mediapipe_selfie_segmentation,
  Apache-2.0), compiled into the `concat-vision` crate; see
  `src/crates/concat-vision/models/NOTICE.md`. The answer when nothing
  has been downloaded.
- Robust Video Matting, the MobileNetV3 variant, by Peter Lin and others
  (https://github.com/PeterL1n/RobustVideoMatting, GPL-3.0), from that
  repository's releases, downloaded on first use. The person model.
- IS-Net from "Highly Accurate Dichotomous Image Segmentation" by Qin and
  others (https://github.com/xuebinqin/DIS, Apache-2.0), in the ONNX
  export the rembg project publishes
  (https://github.com/danielgatis/rembg, MIT), downloaded on first use.
  The object model.
- SlimSAM (https://github.com/czg1225/SlimSAM, Apache-2.0), in the ONNX
  export published at https://huggingface.co/Xenova/slimsam-77-uniform
  (Apache-2.0), downloaded on first use. The brushes' model.

Downloaded models live in the app's data directory under `cutout-models`
and are never bundled; the three that are downloaded come from BobbyCat's own
mirror of the sources named above, described below. They are all run by
ONNX Runtime
(https://github.com/microsoft/onnxruntime, MIT) through the `ort` crate
(https://github.com/pykeio/ort, MIT OR Apache-2.0), with the platform's
own accelerator behind it where the runtime has one: CoreML on macOS and
iOS, NNAPI on Android. How each platform carries the runtime is under
"ONNX Runtime" above.

## The model mirror

Every downloaded model named above is mirrored onto a release of BobbyCat's own
repository, and the app fetches it from there; the upstream each was
obtained from is the fallback and is named above in every case. The table of
what is mirrored, and the digest each download is checked against, is
`models/manifest.toml`; `.github/workflows/models.yml` is what fills the
mirror.

Mirroring is redistribution, and each model keeps the licence it arrived
under - Apache-2.0 for SlimSAM and IS-Net, BSD-3-Clause for Real-ESRGAN,
MIT for Chatterbox Turbo and the whisper conversions, GPL-3.0 for Robust
Video Matting. The Kokoro (Apache-2.0) and Pocket TTS (CC-BY-4.0) bundles
stay on the mirror for releases up to 0.2.8, which download them. Those terms are met
by the attributions above and by the licence files each mirrored archive
carries; a mirrored file is a verbatim copy, never a modification. Nothing
in the mirror is bundled with the app, and BobbyCat claims no rights over any
of it.

## Effect preview photograph

The effect catalogue cards are drawn from a photograph by Sou Jest on
Unsplash (https://unsplash.com/@soujest,
https://unsplash.com/photos/2v921tlqdXE), used under the Unsplash License. The still lives at `src/crates/concat-host/assets/card-still.jpg`
and is embedded in the app; each card is the effect's own shader run over
it on the GPU when the app first needs the card (`concat-host`'s
`cards.rs`).

## Additional fonts, sounds, transitions and stickers

- **LXGW WenKai TC, Long Cang, Ma Shan Zheng, ZCOOL KuaiLe, ZCOOL QingKe HuangYou,
  and ZCOOL XiaoWei**: SIL Open Font License 1.1. Unmodified regular fonts
  from https://github.com/google/fonts/tree/4662aa00aa3cbe69de11428b65ead922c2ab9683/ofl.
  Copyright and licence files are alongside the fonts in
  `src/crates/concat-text/fonts/` and in `licenses/fonts/` in the Windows package.
- **Kenney sound effects**: CC0 1.0. Interface Sounds 1.0 is sourced from the
  `hipdiscovery/Free-Sound-Effects` mirror at `d62e5880fe4206f504df25c1074a8c8314a170ba`.
  The additional UI, Digital, Impact, and Sci-fi clips are encoded copies documented in
  https://github.com/Barty-Bart/motion-graphics/blob/3d83d987d658601d8a1269eb691622bdcd427335/skills/sound-effects/LICENSES.md.
  Original pack URLs, authors and checksums are in
  `assets/audio/community/manifest.json`.
- **Polka Dots Curtain** by bobylito and **Simple Flip** by nwoeanhinnogaehr:
  WGSL adaptations of https://github.com/gl-transitions/gl-transitions/tree/68fb884955cd639ca799d48b237e553040ff7d61/transitions.
  MIT. See `assets/licenses/GL-Transitions.txt`.
- **OpenMoji stickers** by OpenMoji: CC BY-SA 4.0. Source and attribution
  are in `assets/stickers/openmoji/README.md`.
- **Source Han Serif CN** by Adobe and contributors, **Smiley Sans** by
  atelier anchor, **Fusion Pixel 12px Prop zh-Hans** by TakWolf and
  contributors, and **Iansui** by ButTaiwan and contributors: SIL Open Font
  License 1.1. Unmodified fonts from the upstream releases
  [2.003R](https://github.com/adobe-fonts/source-han-serif/releases/tag/2.003R),
  [v2.0.1](https://github.com/atelier-anchor/smiley-sans/releases/tag/v2.0.1),
  [2026.11.10](https://github.com/TakWolf/fusion-pixel-font/releases/tag/2026.11.10),
  and [v1.020](https://github.com/ButTaiwan/iansui/releases/tag/v1.020),
  respectively. See `src/crates/concat-text/fonts/LICENSE-*.txt` for the
  licence texts, including Fusion Pixel's three upstream notices.
- **Fluent Emoji 3D** by Microsoft (MIT), **Tabler Icons** by Paweł Kuna
  (MIT) and **Kitbitz** by CaptExcellent (CC0 1.0): 76 unmodified images.
  Pinned source URLs, file digests and full notices are in
  `assets/stickers/batch1/`.

## Study sources (independent reimplementation)

| File | Source repository | Author | Independent implementation |
| --- | --- | --- | --- |
| `src/crates/concat-autoedit/src/prompts.rs` | autoclip | zhouxiaoka | Wrote local genre rules for ranking complete caption excerpts using the study notes. |
| `src/crates/concat-autoedit/src/highlights.rs` | autoclip | zhouxiaoka | Adapted the idea of evidence-bound quotes and ranges to BobbyCat's project and undo model. |
| `src/crates/concat-mcp/src/voiceover.rs` | ComeCut | juntaosun | Combined the existing caption, chat and Windows voice providers with alignment and atomic track insertion. |
| `src/crates/concat-eval/` | WeftCut | WeftCut contributors | Studied curve segments and extrapolation semantics. Extended the existing Rust easing and envelope code for native and WebAssembly evaluation. |
| `src/crates/concat-core/src/timeline.rs` | [WeftCut](https://github.com/WeftCut/WeftCut) | WeftCut contributors | Studied the five roles and protected lanes in `docs/data-model.md`. Implemented the track model, editing rules and Slint headers independently in BobbyCat. |

## Bundled media licence supplement (package paths)

The Windows package carries the itemised source lists and licence texts under
`licenses/`; see `licenses/README-BobbyCat.md` for the full index.

- **Community audio (382 files, including short music cues)**: CC0 1.0. The catalogue is embedded in
  the executable and the same files ship in `resources/assets/audio/community/`;
  `licenses/audio/community/manifest.json` lists each file's author, pack URL,
  byte size and SHA-256. Sources by pack: Kenney Interface Sounds (100),
  UI Audio (4), Digital Audio (13), Sci-fi Sounds (5), Impact Sounds (34),
  RPG Audio (50), Kenney Music Jingles (85 short one-shots), Casino Audio
  (54 card, chip and dice Foley sounds), IndieDevs
  "10 Track Modern Chiptune Demo" (10), and artisticdude RPG Sound Pack
  (27 original short sounds: 19 Foley and 8 labelled action/transition sounds). The upstream licence texts for
  Interface Sounds, Music Jingles and Casino Audio are in
  `licenses/audio/community/LICENSE-Kenney-Interface.txt`,
  `licenses/audio/community/LICENSE-Kenney-MusicJingles.txt`, and
  `licenses/audio/community/LICENSE-Kenney-CasinoAudio.txt`.
  Casino Audio 1.1 is sourced from https://kenney.nl/assets/casino-audio,
  credited to Kenney Vleugels under CC0 1.0.
  Music Jingles is sourced from https://kenney.nl/assets/music-jingles,
  credited to Kenney Vleugels, under CC0 1.0. These are short sound effects,
  not background music tracks. Other pack sources are in the manifest.
  The artisticdude sounds are original unmodified WAV files from
  https://opengameart.org/content/rpg-sound-pack. The author's CC0 declaration,
  attribution and archive hash are recorded in
  licenses/audio/community/SOURCE-artisticdude-RPG.txt; the upstream legal
  code is licenses/audio/community/LICENSE-CC0-1.0.txt.
  Both are copied to the installer licence directory.
- **BobbyCat-generated sounds (10 files)**: CC0 1.0. See
  `licenses/audio/local/manifest.json` and `assets/audio/manifest.json`.
- **Music tracks (11 files: 10 IndieDevs + `music-pulse-loop.wav`)**: CC0 1.0.
  See `licenses/audio/music/index.json` and `resources/assets/music/index.json`.
- **Community film posters (20 images)**: CC BY 4.0. Per-item author, title,
  source URL and SHA-256 are in `licenses/community/sources.json`. The two
  posters listed at the end of this file (18.jpg, 19.jpg) are part of that set.
- **DeepFilterNet 3 model licences**: MIT and Apache-2.0 texts ship in
  `licenses/DeepFilterNet3/`.

Paths such as `assets/...` elsewhere in this file refer to the source tree; in
the installed package the same material lives under `resources/assets/...` and
`licenses/...`.

### Kimi4 supplemental title fonts

- **Liu Jian Mao Cao**: Copyright 2018 The Liu Jian Mao Cao Project Authors. SIL Open Font License 1.1. Original font files from Google Fonts commit ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9 (https://github.com/googlefonts/liujianmaocao). See `fonts/LICENSE-LiuJianMaoCao.txt`.
- **Zhi Mang Xing**: Copyright 2018 The Zhi Mang Xing Project Authors. SIL Open Font License 1.1. Original font files from Google Fonts commit ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9 (https://github.com/googlefonts/zhimangxing). See `fonts/LICENSE-ZhiMangXing.txt`.
- **LXGW WenKai Mono TC**: Copyright 2024 The LXGW WenKai Project Authors. SIL Open Font License 1.1. Original font files from Google Fonts commit ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9 (https://github.com/lxgw/LxgwWenkaiTC). See `fonts/LICENSE-LXGWWenKaiMonoTC.txt`.
- **Poppins**: Copyright 2020 The Poppins Project Authors. SIL Open Font License 1.1. Original font files from Google Fonts commit ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9 (https://github.com/itfoundry/Poppins). See `fonts/LICENSE-Poppins.txt`.
- **Lato**: Lukasz Dziedzic, tyPoland. SIL Open Font License 1.1. Original font files from Google Fonts commit ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9 (https://github.com/googlefonts/lato). See `fonts/LICENSE-Lato.txt`.

### YuNet local face detector (Windows)

- The fixed face_detection_yunet_2023mar.onnx graph is from [OpenCV Zoo,
  pinned commit f12e12798e8314f7c074a6656816c048dcc95b7a](https://github.com/opencv/opencv_zoo/tree/f12e12798e8314f7c074a6656816c048dcc95b7a/models/face_detection_yunet).
  Copyright 2020 Shiqi Yu; [MIT License](https://raw.githubusercontent.com/opencv/opencv_zoo/f12e12798e8314f7c074a6656816c048dcc95b7a/models/face_detection_yunet/LICENSE).
  Model SHA-256: 8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4.
  The complete upstream license accompanies the model at
  resources/models/yunet/LICENSE-YuNet.txt in the Windows package
  (assets/models/yunet/LICENSE-YuNet.txt in source).
- The local Rust decoder follows the published tensor contract described by
  [OpenCV FaceDetectorYN 4.10.0](https://github.com/opencv/opencv/blob/4.10.0/modules/objdetect/src/face_detect.cpp).
  It reports candidate face rectangles and model scores; it does not identify
  people, store facial embeddings, or upload frames.
