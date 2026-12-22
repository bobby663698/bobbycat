# The BobbyCat sound library

The Library's **Audio** page carries a **BobbyCat** shelf of built-in sounds
and music. The original and community catalogues are available offline.
Each sound is copied into the app's cache on first use and checked against
its SHA-256. A catalogue refresh can still add downloadable entries.

`tools/make_audio.py` writes the original CC0-1.0 WAVs and their manifest.
`assets/audio/community/` contains CC0-1.0 sound effects and music from Kenney, IndieDevs and artisticdude, with their
author and original pack URL in a separate manifest. `bundled.rs` lists the
files compiled from those two catalogues. Regenerating the original sounds
leaves the community catalogue and its files intact.

```sh
python3 tools/make_audio.py     # rewrites assets/audio/ and its manifest
```

## Layout

```text
assets/audio/
  manifest.json
  whoosh-air-short.wav
  whoosh-deep-slow.wav
  impact-low-thud.wav
  impact-metal-tick.wav
  riser-short-tension.wav
  sub-drop-down.wav
  click-ui-soft.wav
  pop-bubble.wav
  ambience-room-tone.wav
  music-pulse-loop.wav
```

The original WAVs sit flat in `assets/audio/`. A catalogue refresh fetches
downloadable additions from:

```text
https://raw.githubusercontent.com/bobby663698/bobbycat/main/assets/audio/manifest.json
```

and each sound from, in order:

1. the release mirror: `https://github.com/bobby663698/bobbycat/releases/download/audio-v1/<file>`
2. the repository itself: `https://raw.githubusercontent.com/bobby663698/bobbycat/main/assets/audio/<file>`

Upload the files to an `audio-v1` release as well when one is made, so a file
that moves in the repository cannot break the shelf. Whichever source the
bytes come from, they are checked against the manifest's `sha256`. The URLs
are constants in `src/crates/concat-host/src/models.rs`: `SOUNDS_MANIFEST`,
`SOUNDS_REPO` and `SOUNDS_RELEASE`.

## The manifest

`version` is 1. `sounds` is a list, in the order the shelf shows them, of:

| field | what it is |
| --- | --- |
| `id` | stable for ever, `[a-z0-9-]`; the cache is keyed on it |
| `name` | the row's title |
| `category` | Sound category, such as Whoosh, Impact, Riser, Ambience, Music or Interface |
| `file` | the file's name, with no folder in it |
| `duration` | seconds |
| `bytes` | the size, for the progress bar |
| `license` | `CC0-1.0`; anything else is not offered |
| `source` | how the sound was made, or its original pack URL |
| `author` | the creator of the sound |
| `sha256` | lowercase hex of the bytes; a download that misses it is thrown away |

An entry missing its digest, its plain file name, or its CC0 licence is
dropped before the shelf ever sees it. The bundled catalogue takes priority
for matching IDs and remains usable if a refresh fails.
